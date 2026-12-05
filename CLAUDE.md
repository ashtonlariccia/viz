# Viz — compiler project

Viz is a low-level, general-purpose language. `vzc` is its compiler, written in Rust.
Source files use `.vz`. The current target is **v0**: the smallest language that exercises
the full pipeline end to end.

## Source of truth

- `v0.md` is the language spec, `v0.2.md` is the v0.2 change on top of it, `v0.2.1.md` adds the
  temporary `@debug` builtin on top of that, `v0.3.md` adds casts and floats, `v0.4.md` adds `match`,
  `v0.4.1.md` adds enums and structs, `v0.4.2.md` adds pointers, `v0.4.3.md` adds arrays, slices,
  strings and `undef`, `v0.4.4.md` adds modules and imports, `v0.4.5.md` adds raw syscalls, `isize`
  and freestanding binaries, `v0.4.6.md` adds the error model, `v0.4.7.md` adds generics, type
  inference and context parameters, and `v0.4.8.md` adds allocator primitives (`@sizeof`, `@alignof`,
  pointer casts, `@slice_from`, `@bytes_as`, `@as_bytes`, `defer`/`errdefer`).
  They win over this file, over comments, and over your own ideas.
- If the spec doesn't cover a case, **stop and ask Ashton**. Propose an answer, but don't pick one silently.
  Once he decides, add it to the spec file it belongs to (`v0.2.md` for v0.2 features) in the same change
  as the code.
- Implement only what v0, v0.2, v0.2.1, v0.3, v0.4, v0.4.1, v0.4.2, v0.4.3, v0.4.4, v0.4.5, v0.4.6, v0.4.7 and v0.4.8 specify. Deferred features (see "Deferred and open items" in `v0.md`)
  get no code, stubs, or keywords. No speculative generality.
- `README.md` describes the current language. Whenever a version lands, update its current version,
  feature list, specs table and example in the same change.

## Versioning

- 0.x (minor) = a language phase; bumps only for a major new capability.
- 0.x.y (patch) = one feature milestone within a phase.
- 1.0 = stable language with a mature stdlib. Far off.
- Existing tags stay. Roadmap:
  v0.4.1 enums + structs · v0.4.2 pointers · v0.4.3 arrays, slices,
  strings, undef · v0.4.4 modules/imports · v0.4.5 OS access ·
  v0.4.6 error model · v0.4.7 generics, inference and context params ·
  v0.4.8 allocator primitives (`@sizeof`, `@alignof`, pointer `as`/`as!`,
  `@slice_from`, `@bytes_as`, `@as_bytes`, `defer`/`errdefer`) · v0.5 stdlib-ready.

## Working agreement

- Claude writes most of the compiler. Ashton writes some parts himself.
- Modules Ashton owns are listed under **Ownership** below. Don't edit them without asking.
  If a change you need touches one, describe the change and let him make it.
- When Ashton asks how something works, explain the code you wrote. Don't just paste more code.
- No new crate dependencies without asking. v0 uses `std` only (`colored` comes later, for diagnostics).
- Don't commit, push, or touch git unless asked.
- Keep changes small and reviewable: one pipeline stage or one feature per change.

### Ownership

| Module | Owner |
| --- | --- |
| _(fill in as Ashton claims parts)_ | Ashton |
| everything else | Claude |

## Architecture

```
.vz source → lexer → parser → AST → sema → IR → C codegen → cc → binary
```

Suggested layout (adjust only with a reason):

```
src/
  main.rs       CLI: `vzc file.vz` → ./file
  driver.rs     runs the phases, stops after a phase that reported errors
  diag.rs       Span, Diagnostic, error/warning rendering
  token.rs      token kinds
  load.rs       module loader: follows `use`s, lexes and parses each file once
  lexer.rs      hand-written lexer
  ast.rs        AST types
  parser.rs     hand-written recursive descent + precedence climbing
  sema.rs       name resolution, type checking, const evaluation, all static checks
  ir.rs         IR types
  lower.rs      AST → IR
  codegen_c.rs  IR → C source
  runtime.c     the C runtime emitted into every program: _start, syscalls, traps, the
                unhandled-error hook, @debug output
tests/
  pass/         programs that must compile and exit with a given code
  fail/         programs that must be rejected at a given location
  fixtures/std/  the stdlib that tests import, through `VIZ_STD`
  run.rs        test harness
```

### Rules per phase

- **Lexer/parser:** hand-written, no parser generators. Every token and AST node carries a `Span`.
- **Parser:** precedence climbing matching the six levels in `v0.md`. Comparisons are non-associative:
  `a < b < c` is a parse error, not a type error.
- **Sema:** collect all top-level declarations first, so functions and global consts can be used before
  they're declared. Evaluate global consts at compile time; detect cycles and overflow there.
- **IR: basic blocks from day one.** Typed three-address instructions on numbered temporaries,
  plus terminators (`ret`, `jmp`, `br`). v0 already needs branches: `&&`/`||` short-circuit, and
  division traps. Don't design a single-block-per-function IR "for now".
- **Evaluation order is left to right.** Three-address IR enforces this naturally: lower every
  argument into a temporary, in order, before the call.

## C backend rules

C silently breaks several v0 rules. The generated code must work around each one:

- **Types:** `#include <stdint.h>` / `<stddef.h>`. `iN`/`uN` → `intN_t`/`uintN_t`,
  `usize` → `size_t`, `bool` → `uint8_t`.
- **Integer promotion:** in C, `u8 + u8` is computed as `int`. **Cast every arithmetic result back to its
  Viz type immediately.** This is the easiest bug to ship.
- **Wrapping signed arithmetic:** signed overflow is UB in C. Do `+ - *` and unary `-` in the unsigned
  type of the same width, then convert back. Don't rely on `-fwrapv`.
- **Division and `%`:**
  - divisor `0` → trap
  - `MIN / -1` → result `MIN` (guarded, not UB)
  - `MIN % -1` → result `0` (also UB in C; guard it)
  - C's truncation toward zero already matches the spec.
- **Names:** prefix every Viz identifier (e.g. `vz_`) so a Viz name can never collide with a C keyword
  or libc symbol.
- **Entry point:** the runtime's `_start` calls `uint8_t vzrt_run(void) { return vz_<run-name>(); }`, which
  codegen emits, and exits with its result. There is no C `main` and no C library.
- **Global consts** are folded at compile time; emit literals (or `static const`).
- Invoke `cc -std=c11 -O2 -ffp-contract=off -fno-strict-aliasing -nostdlib -static -ffreestanding -fno-stack-protector -fno-builtin`
  from PATH on `<name>.vz.c` in the current directory, and keep it. `-fno-strict-aliasing` is required because
  `@bytes_as` and pointer casts reinterpret memory.
- **Layout:** sizes and alignments are computed in sema by C's rules, and every struct, array and slice type the
  generated C uses gets a `_Static_assert` on its `sizeof` and `_Alignof`, so a mismatch fails the build.
  These are internal flags; `vzc` itself takes none in v0. Never use `-ffast-math`. When targeting 32-bit x86,
  `-msse2 -mfpmath=sse` are also required, so float math doesn't run at 80-bit x87 precision.
  Tests only run on x86_64, so vzc doesn't pass them yet.

## Diagnostics

- Format: `file.vz:LINE:COL: error: message`, then the source line, then a `^` under the column.
  Warnings use `warning:`. A note (`note:`, same shape) points at a related place and is printed right after
  the error it belongs to. Lines and columns are 1-based. Columns count bytes; source outside
  comments is ASCII, so bytes equal characters.
- Report every error within a phase, then stop before the next phase.
- Warnings never fail the build. v0 warnings: unused variable, ignored non-void return value,
  trailing comma, unconditional recursion, unreachable code.
- Messages are short, lowercase, and name the thing: `error: cannot assign to const 'base'`.
- The compiler must never panic on any input. A panic is a bug and gets a regression test.

## Testing

Every feature lands with tests. Each test is a `.vz` file, or a directory of them whose root file is
`main.vz`, with a header comment (in `main.vz` for a directory):

```
// expect: 42            tests/pass: must compile, run, and exit with 42
// error: 3:14           tests/fail: must be rejected with an error at line 3, col 14
// error: geo.vz:3:14    the same, in another file of a directory test
// warning: 5:9          optional, in either folder: a warning must appear here
// note: 2:9             optional, in either folder: a note must appear here
// trap                  tests/pass: must compile, then abort at runtime with a trap
// trap: index out of bounds: index 7, length 6
//                       the same, and the trap message must be exactly this
```

- `cargo test` runs the harness over both folders.
- Cover the edges the spec names: wrap at every width, `MIN / -1`, divide by zero, out-of-range
  literals, shadowing, naming rules, missing returns, const cycles, const overflow.
- The example program in `v0.md` (exit code 42) is the first acceptance test.
- Every new type kind (arrays, slices, ...) gets added to the operator matrix in the same change.

## Build order

Get each step green before starting the next:

1. **Walking skeleton:** `run main() -> u8 { return 0; }` → binary that exits 0, plus the test harness.
2. Integer literals for every type, range checks, char literals, `true`/`false`.
3. `const`/`var` locals, assignment, zero-init.
4. Operators: precedence, type rules, wrapping, short-circuit, traps.
5. Functions: params, calls in any order, argument checks, `-> void`.
6. Global consts: compile-time evaluation, cycle and overflow detection.
7. Static checks: shadowing ban, naming rules, return on every path, all warnings.
8. Diagnostics pass: every error has a precise span and a clear message.
