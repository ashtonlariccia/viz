use std::env;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode};

const SIGABRT: i32 = 6;

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let work = env::temp_dir().join(format!("vzc-tests-{}", process::id()));
    let mut total = 0;
    let mut failed = 0;
    for dir in ["pass", "fail"] {
        // A test is a `.vz` file, or a directory of them whose root file is `main.vz`.
        let mut tests: Vec<PathBuf> = fs::read_dir(root.join(dir))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| !path.file_name().unwrap().to_string_lossy().starts_with('.'))
            .filter(|path| path.is_dir() || path.extension().is_some_and(|e| e == "vz"))
            .collect();
        tests.sort();
        for test in tests {
            total += 1;
            let file_name = test.file_name().unwrap().to_owned();
            let name = format!("{dir}/{}", file_name.display());
            let work = work.join(dir).join(&file_name);
            match run_test(&test, dir == "pass", &work) {
                Ok(()) => println!("ok   {name}"),
                Err(e) => {
                    failed += 1;
                    println!("FAIL {name}: {e}");
                }
            }
        }
    }
    total += 1;
    match debug_pointer(&work.join("debug_pointer")) {
        Ok(()) => println!("ok   @debug pointer format"),
        Err(e) => {
            failed += 1;
            println!("FAIL @debug pointer format: {e}");
        }
    }
    total += 1;
    match static_elf(&work.join("static_elf")) {
        Ok(()) => println!("ok   static, freestanding binary"),
        Err(e) => {
            failed += 1;
            println!("FAIL static, freestanding binary: {e}");
        }
    }
    total += 1;
    match default_std(&work.join("default_std")) {
        Ok(()) => println!("ok   stdlib in the repo"),
        Err(e) => {
            failed += 1;
            println!("FAIL stdlib in the repo: {e}");
        }
    }
    total += 1;
    match layout_asserts(&work.join("layout_asserts")) {
        Ok(()) => println!("ok   layout checks in the generated C"),
        Err(e) => {
            failed += 1;
            println!("FAIL layout checks in the generated C: {e}");
        }
    }
    total += 1;
    match int128_helpers(&work.join("int128_helpers")) {
        Ok(()) => println!("ok   128-bit helpers link with gcc and clang at -O0 and -O2"),
        Err(e) => {
            failed += 1;
            println!("FAIL 128-bit helpers link with gcc and clang at -O0 and -O2: {e}");
        }
    }
    total += 1;
    match misaligned_trap(&work.join("misaligned_trap")) {
        Ok(()) => println!("ok   misaligned @bytes_as trap message"),
        Err(e) => {
            failed += 1;
            println!("FAIL misaligned @bytes_as trap message: {e}");
        }
    }
    for (k, what) in [
        "",
        " with types from another module",
        " in a generic function",
    ]
    .into_iter()
    .enumerate()
    {
        total += 1;
        let dir = work.join(format!("matrix{k}"));
        let (cases, bugs) = match k {
            0 => matrix(&dir, false),
            1 => matrix(&dir, true),
            _ => generic_matrix(&dir),
        };
        if bugs.is_empty() {
            println!("ok   operator matrix{what} ({cases} cases)");
        } else {
            failed += 1;
            println!(
                "FAIL operator matrix{what}: {} of {cases} cases",
                bugs.len()
            );
            for bug in bugs {
                println!("     {bug}");
            }
        }
    }
    fs::remove_dir_all(&work).unwrap();
    println!("\n{} passed, {failed} failed", total - failed);
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Runs the test `test`, a file or a directory, building in `dir`. Stdlib imports find the fixture
/// stdlib.
fn run_test(test: &Path, pass: bool, dir: &Path) -> Result<(), String> {
    let file = if test.is_dir() {
        test.join("main.vz")
    } else {
        test.to_path_buf()
    };
    let src = fs::read_to_string(&file).unwrap();
    let mut exit_code = None;
    let mut trap = false;
    let mut trap_message = None;
    let mut stdout = None;
    let mut run_stderr_want = None;
    let mut want = Vec::new();
    for line in src.lines() {
        let Some(header) = line.strip_prefix("//") else {
            break;
        };
        let header = header.trim();
        if let Some(code) = header.strip_prefix("expect:") {
            let code = code.trim().parse::<i32>();
            exit_code = Some(code.map_err(|e| format!("bad 'expect:' header: {e}"))?);
        } else if header == "trap" {
            trap = true;
        } else if let Some(message) = header.strip_prefix("trap:") {
            trap = true;
            trap_message = Some(message.trim().to_string());
        } else if let Some(line) = header.strip_prefix("stdout:") {
            let out: &mut String = stdout.get_or_insert_default();
            out.push_str(line.trim());
            out.push('\n');
        } else if let Some(line) = header.strip_prefix("stderr:") {
            let err: &mut String = run_stderr_want.get_or_insert_default();
            err.push_str(line.trim());
            err.push('\n');
        } else if let Some(at) = header.strip_prefix("error:") {
            want.push(format!("error {}", at.trim()));
        } else if let Some(at) = header.strip_prefix("warning:") {
            want.push(format!("warning {}", at.trim()));
        } else if let Some(at) = header.strip_prefix("note:") {
            want.push(format!("note {}", at.trim()));
        }
    }
    let expects_error = want.iter().any(|w| w.starts_with("error "));
    if pass && (exit_code.is_some() == trap || expects_error || trap && run_stderr_want.is_some()) {
        return Err(
            "pass test needs exactly one of 'expect:' or 'trap', no 'error:', and no 'stderr:' with 'trap'"
                .into(),
        );
    }
    let run_headers = exit_code.is_some() || trap || stdout.is_some() || run_stderr_want.is_some();
    if !pass && (!expects_error || run_headers) {
        return Err(
            "fail test needs 'error:', and no 'expect:', 'trap', 'stdout:' or 'stderr:'".into(),
        );
    }

    let stem = file.file_stem().unwrap();
    fs::create_dir_all(dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .env(
            "VIZ_STD",
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/std"),
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut got: Vec<String> = stderr.lines().filter_map(|l| location(l, &file)).collect();
    got.sort();
    want.sort();
    if got != want {
        return Err(format!("expected {want:?}, got {got:?}\n{stderr}"));
    }

    if !pass {
        if out.status.success() {
            return Err("compiled, but should have failed".into());
        }
        return Ok(());
    }
    if !out.status.success() {
        return Err(format!("vzc failed\n{stderr}"));
    }
    let run = Command::new(dir.join(stem)).output().unwrap();
    let run_stderr = String::from_utf8_lossy(&run.stderr);
    if trap {
        if run.status.signal() != Some(SIGABRT) || !run_stderr.starts_with("vz: trap: ") {
            return Err(format!("expected a trap, got {}\n{run_stderr}", run.status));
        }
        if let Some(message) = trap_message
            && run_stderr != format!("vz: trap: {message}\n")
        {
            return Err(format!(
                "expected trap message {message:?}, got {run_stderr:?}"
            ));
        }
    } else if run.status.code() != exit_code {
        return Err(format!(
            "expected exit code {exit_code:?}, got {}",
            run.status
        ));
    }
    let run_stdout = String::from_utf8_lossy(&run.stdout);
    if let Some(want) = stdout
        && run_stdout != want
    {
        return Err(format!("expected stdout {want:?}, got {run_stdout:?}"));
    }
    if let Some(want) = run_stderr_want
        && run_stderr != want
    {
        return Err(format!("expected stderr {want:?}, got {run_stderr:?}"));
    }
    Ok(())
}

/// Addresses change between runs, so `@debug` of a pointer is checked by its shape: `0x`, then
/// lowercase hex digits. The same address printed alone and inside a struct must match.
fn debug_pointer(dir: &Path) -> Result<(), String> {
    const SRC: &str = "\
struct Holder {
    target: *i32,
}

run main() -> u8 {
    var x: i32 = 1;
    @debug(&x);
    @debug(Holder { target: &x });
    return 0;
}
";
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("debug_pointer.vz");
    fs::write(&file, SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(format!(
            "vzc failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let run = Command::new(dir.join("debug_pointer")).output().unwrap();
    let stdout = String::from_utf8_lossy(&run.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    let [alone, held] = lines[..] else {
        return Err(format!("expected two lines, got {stdout:?}"));
    };
    let hex = alone.strip_prefix("0x").unwrap_or("");
    if hex.is_empty() || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!("expected 0x and lowercase hex, got {alone:?}"));
    }
    if held != format!("Holder {{ target: {alone} }}") {
        return Err(format!(
            "expected the same address in the struct, got {held:?}"
        ));
    }
    Ok(())
}

/// The generated C checks each struct, array and slice type's layout against the one vzc
/// computed, with a `_Static_assert`.
fn layout_asserts(dir: &Path) -> Result<(), String> {
    const SRC: &str = "\
struct Padded {
    a: u8,
    b: u32,
    c: u8,
}

run main() -> u8 {
    const ps: [Padded, 2] = [Padded { a: 1, b: 2, c: 3 }, ..];
    const view: [const Padded] = ps[..];
    @debug(view.len());
    return 0;
}
";
    // What identifies each type's C struct definition, and the layout to check. Array and slice
    // types are numbered, so their names are read from the definitions.
    const WANT: [(&str, u64, u64); 3] = [
        ("vz_m0_Padded {", 12, 4),
        ("{ vz_m0_Padded e[2]; }", 24, 4),
        ("{ vz_m0_Padded const *ptr; size_t len; }", 16, 8),
    ];
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("layout.vz");
    fs::write(&file, SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(format!(
            "vzc failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let c = fs::read_to_string(dir.join("layout.vz.c")).unwrap();
    for (def, size, align) in WANT {
        let name = c
            .lines()
            .find_map(|l| l.strip_prefix("struct ").filter(|rest| rest.contains(def)))
            .and_then(|rest| rest.split(' ').next())
            .ok_or_else(|| format!("no definition with {def:?} in the generated C"))?;
        let want =
            format!("_Static_assert(sizeof({name}) == {size} && _Alignof({name}) == {align}, ");
        if !c.contains(&want) {
            return Err(format!("no {want:?} in the generated C"));
        }
    }
    Ok(())
}

/// Addresses change between runs, so the trap message of a misaligned `@bytes_as` is checked by
/// its shape: the address is `0x` and lowercase hex.
fn misaligned_trap(dir: &Path) -> Result<(), String> {
    const SRC: &str = "\
run main() -> u8 {
    var words: [u64, 2] = [0, ..];
    const bytes: [u8] = @as_bytes(words[..]);
    @debug(@bytes_as(u32, bytes[1..9]).len());
    return 0;
}
";
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("misaligned.vz");
    fs::write(&file, SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(format!(
            "vzc failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let run = Command::new(dir.join("misaligned")).output().unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    let hex = stderr
        .strip_prefix("vz: trap: bad cast: address 0x")
        .and_then(|rest| rest.strip_suffix(" is not aligned to u32's alignment 4\n"))
        .unwrap_or("");
    if run.status.signal() != Some(SIGABRT)
        || hex.is_empty()
        || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!("expected a misaligned trap, got {stderr:?}"));
    }
    Ok(())
}

/// A compiled program must be a static executable with no C library: no `PT_INTERP` segment
/// asks for a dynamic loader, and no `DT_NEEDED` entry names a shared library.
/// Compiles a program that uses every 128-bit operation, on values the C compiler can't fold, and
/// checks that it links and runs as vzc builds it, then as gcc and clang build it at -O0 and
/// -O2. With no C library, a libgcc helper the runtime doesn't define fails the link.
fn int128_helpers(dir: &Path) -> Result<(), String> {
    const SRC: &str = "\
fn checked(a: i128, b: u128) -> !i128 {
    var x: i128 = try a + a;
    x = try x - a;
    x = try x * a;
    x = try -x;
    var y: u128 = try b + b;
    y = try y - b;
    y = try y * b;
    return x ^ (y as! i128);
}

run main() -> u8 {
    var a: i128 = @syscall_x86_64(39) as i128;
    var b: u128 = a as! u128;
    var f: f64 = (a as! f64) * 1.5;
    var g: f32 = (a as! f32) * 1.5;
    var n: u128 = b & 7;
    @debug(a / 3);
    @debug(a % 3);
    @debug(b / 3);
    @debug(b % 3);
    @debug(-a);
    @debug(a * a);
    @debug(b * b - b + b);
    @debug(((~a & a) | (b as! i128)) ^ a);
    @debug(a << n);
    @debug(a >> n);
    @debug(b << n);
    @debug(b >> n);
    @debug(a as! f64);
    @debug(a as! f32);
    @debug(b as! f64);
    @debug(b as! f32);
    @debug(f as! i128);
    @debug(f as! u128);
    @debug(g as! i128);
    @debug(g as! u128);
    @debug(a < (b as! i128));
    @debug(checked(a, b) catch 0);
    return 0;
}
";
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("wide.vz");
    fs::write(&file, SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(format!(
            "vzc failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let run = Command::new(dir.join("wide")).status().unwrap();
    if !run.success() {
        return Err(format!("the -O2 binary failed: {run}"));
    }
    // The flags vzc passes, with each C compiler, at -O0, where it inlines less, and -O2.
    for compiler in ["gcc", "clang"] {
        for opt in ["-O0", "-O2"] {
            let binary = format!("wide_{compiler}{opt}");
            let out = Command::new(compiler)
                .args([
                    "-std=c11",
                    opt,
                    "-ffp-contract=off",
                    "-fno-strict-aliasing",
                    "-nostdlib",
                    "-static",
                    "-ffreestanding",
                    "-fno-stack-protector",
                    "-fno-builtin",
                    "-o",
                    &binary,
                    "wide.vz.c",
                ])
                .current_dir(dir)
                .output()
                .map_err(|e| format!("cannot run {compiler}: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "{compiler} {opt} failed\n{}",
                    String::from_utf8_lossy(&out.stderr)
                ));
            }
            let run = Command::new(dir.join(&binary)).status().unwrap();
            if !run.success() {
                return Err(format!("the {compiler} {opt} binary failed: {run}"));
            }
        }
    }
    Ok(())
}

fn static_elf(dir: &Path) -> Result<(), String> {
    const SRC: &str = "\
run main() -> u8 {
    @debug(1.5 as f64);
    return 0;
}
";
    const PT_DYNAMIC: u64 = 2;
    const PT_INTERP: u64 = 3;
    const DT_NEEDED: u64 = 1;
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("elf.vz");
    fs::write(&file, SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(format!(
            "vzc failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let elf = fs::read(dir.join("elf")).unwrap();
    // A little-endian integer of `len` bytes at `at`.
    let field = |at: u64, len: u64| -> Result<u64, String> {
        let bytes = elf
            .get(at as usize..(at + len) as usize)
            .ok_or_else(|| format!("truncated ELF file: {len} bytes at {at}"))?;
        Ok(bytes.iter().rev().fold(0, |v, &b| v << 8 | u64::from(b)))
    };
    // A 64-bit little-endian ELF file.
    if elf.get(..6) != Some(b"\x7fELF\x02\x01") {
        return Err("not a 64-bit little-endian ELF file".to_string());
    }
    let (phoff, phentsize, phnum) = (field(0x20, 8)?, field(0x36, 2)?, field(0x38, 2)?);
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        match field(ph, 4)? {
            PT_INTERP => return Err("it has a PT_INTERP segment".to_string()),
            PT_DYNAMIC => {
                let (offset, size) = (field(ph + 8, 8)?, field(ph + 32, 8)?);
                for entry in (offset..offset + size).step_by(16) {
                    if field(entry, 8)? == DT_NEEDED {
                        return Err("it has a DT_NEEDED entry".to_string());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Turns `root:3:14: error: ...` into `error 3:14`, and `<root's dir>/geo.vz:3:14: error: ...`
/// into `error geo.vz:3:14`.
fn location(line: &str, root: &Path) -> Option<String> {
    let (file, rest) = match line.strip_prefix(root.to_str()?) {
        Some(rest) => ("", rest),
        None => {
            let dir = format!("{}/", root.parent()?.to_str()?);
            let rest = line.strip_prefix(&dir)?;
            let at = rest.find(".vz:")? + 3;
            (&rest[..at], &rest[at..])
        }
    };
    let mut parts = rest.strip_prefix(':')?.splitn(4, ':');
    let line = parts.next()?;
    let col = parts.next()?;
    let kind = parts.next()?.trim();
    let at = if file.is_empty() {
        String::new()
    } else {
        format!("{file}:")
    };
    Some(format!("{kind} {at}{line}:{col}"))
}

/// A type kind in the operator matrix: its Viz type, and an operand of that kind at runtime, as
/// a folded local const, and in a global const initializer.
struct Kind {
    ty: &'static str,
    var: &'static str,
    local: &'static str,
    global: &'static str,
}

const KINDS: [Kind; 19] = [
    Kind {
        ty: "i32",
        var: "i",
        local: "ci",
        global: "GI",
    },
    Kind {
        ty: "u8",
        var: "u",
        local: "cu",
        global: "GU",
    },
    Kind {
        ty: "isize",
        var: "z",
        local: "cz",
        global: "GZ",
    },
    // The one integer type that converts to and from pointers.
    Kind {
        ty: "usize",
        var: "w",
        local: "cw",
        global: "GW",
    },
    Kind {
        ty: "i128",
        var: "h",
        local: "ch",
        global: "GH",
    },
    Kind {
        ty: "u128",
        var: "q",
        local: "cq",
        global: "GQ",
    },
    Kind {
        ty: "f64",
        var: "f",
        local: "cf",
        global: "GF",
    },
    Kind {
        ty: "bool",
        var: "b",
        local: "cb",
        global: "GB",
    },
    Kind {
        ty: "Mode",
        var: "e",
        local: "ce",
        global: "GE",
    },
    Kind {
        ty: "Point",
        var: "s",
        local: "cs",
        global: "GS",
    },
    Kind {
        ty: "*i32",
        var: "p",
        local: "cp",
        global: "&GI",
    },
    Kind {
        ty: "[i32, 2]",
        var: "a",
        local: "ca",
        global: "GA",
    },
    Kind {
        ty: "[const i32]",
        var: "sl",
        local: "csl",
        global: "GSL",
    },
    Kind {
        ty: "Oops",
        var: "er",
        local: "cer",
        global: "GR",
    },
    Kind {
        ty: "Box(i32)",
        var: "g",
        local: "cg",
        global: "GG",
    },
    // Literals, a path of their own: numbers and array literals take their type from context.
    Kind {
        ty: "i32",
        var: "3",
        local: "3",
        global: "3",
    },
    Kind {
        ty: "f64",
        var: "2.5",
        local: "2.5",
        global: "2.5",
    },
    Kind {
        ty: "[i32, 2]",
        var: "[1, 2]",
        local: "[1, 2]",
        global: "[1, 2]",
    },
    Kind {
        ty: "[const u8]",
        var: "\"ab\"",
        local: "\"ab\"",
        global: "\"ab\"",
    },
];

const BINARY: [&str; 18] = [
    "+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "&&", "||", "&", "|", "^", "<<",
    ">>",
];
const UNARY: [&str; 5] = ["-", "!", "*", "&", "~"];
const COMPOUND: [&str; 10] = ["+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>="];
const CASTS: [&str; 2] = ["as", "as!"];
const TARGETS: [&str; 17] = [
    "i32",
    "u8",
    "isize",
    "usize",
    "i128",
    "u128",
    "f64",
    "bool",
    "Mode",
    "Point",
    "*i32",
    "*const i32",
    "*u8",
    "[i32, 2]",
    "[const i32]",
    "Oops",
    "Box(i32)",
];

const MATRIX_DECLS: &str = "\
enum Mode: u8 { Read, Write }
struct Point { pub x: i32, pub y: i32, pub fn get(const self) -> i32 { return *self.x; } pub fn bump(self) -> void { *self.x += 1; } }
const GI: i32 = 7;
const GU: u8 = 200;
const GZ: isize = -5;
const GW: usize = 4096;
const GH: i128 = -9;
const GQ: u128 = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF;
const GF: f64 = 1.5;
const GB: bool = true;
const GE: Mode = Mode::Write;
const GS: Point = Point { x: 1, y: 2 };
const GA: [i32, 2] = [1, 2];
const GSL: [const i32] = GA[..];
error Oops { Bad, Worse }
const GR: Oops = Oops::Bad;
struct Box(T: type) { pub v: T, pub fn get(const self) -> T { return *self.v; } }
const GG: Box(i32) = Box(i32) { v: 3 };
fn boom(c: bool) -> !i32 { if (c) { return Oops::Bad; } return 4; }
";

const MATRIX_LOCALS: &str = "\
    var i: i32 = 7;
    var u: u8 = 200;
    var z: isize = -5;
    var w: usize = 4096;
    var h: i128 = -9;
    var q: u128 = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF;
    var f: f64 = 1.5;
    var b: bool = true;
    var e: Mode = Mode::Write;
    var s: Point = Point { x: 1, y: 2 };
    var p: *i32 = &i;
    var a: [i32, 2] = [1, 2];
    var sl: [const i32] = a[..];
    var er: Oops = Oops::Worse;
    var g: Box(i32) = Box(i32) { v: 3 };
    const ci: i32 = 7;
    const cu: u8 = 200;
    const cz: isize = -5;
    const cw: usize = 4096;
    const ch: i128 = -9;
    const cq: u128 = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF;
    const cf: f64 = 1.5;
    const cb: bool = true;
    const ce: Mode = Mode::Write;
    const cs: Point = Point { x: 1, y: 2 };
    const cp: *i32 = &i;
    const ca: [i32, 2] = [1, 2];
    const csl: [const i32] = a[..];
    const cer: Oops = Oops::Bad;
    const cg: Box(i32) = Box(i32) { v: 3 };
    var by: [u64, 4] = [0, ..];
";

/// The names `MATRIX_DECLS` declares.
const DEFS: [&str; 19] = [
    "Mode", "Point", "GI", "GU", "GZ", "GW", "GF", "GB", "GE", "GS", "GA", "GSL", "Oops", "GR",
    "boom", "Box", "GG", "GH", "GQ",
];

/// `src` with each name in `DEFS` qualified as `defs::name`.
fn qualify(src: &str) -> String {
    let mut out = String::new();
    let mut rest = src;
    while let Some(c) = rest.chars().next() {
        let len = if c.is_ascii_alphabetic() || c == '_' {
            rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len())
        } else {
            c.len_utf8()
        };
        let word = &rest[..len];
        if DEFS.contains(&word) {
            out.push_str("defs::");
        }
        out.push_str(word);
        rest = &rest[len..];
    }
    out
}

/// Compiles and runs a program that imports `placeholder` from the repo's `std/`, which `vzc`
/// finds without `VIZ_STD`.
fn default_std(dir: &Path) -> Result<(), String> {
    const SRC: &str = "\
use placeholder;

run main() -> u8 {
    return placeholder::placeholder();
}
";
    fs::create_dir_all(dir).unwrap();
    let file = dir.join("main.vz");
    fs::write(&file, SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .env_remove("VIZ_STD")
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(format!(
            "vzc failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let run = Command::new(dir.join("main")).status().unwrap();
    if run.code() != Some(0) {
        return Err(format!("expected exit code 0, got {run}"));
    }
    Ok(())
}

/// Every operator, `@syscall_x86_64` and the memory builtins with each argument, and `try`,
/// `catch` and postfix `!`, against every type kind, in four contexts: runtime operands, folded
/// local consts, an
/// initializer whose declared type is a hint, and a global const initializer (compound
/// assignment uses the first and second, plus global consts as targets). `try`, `catch` and `!`
/// run in a `run` that returns an error union. Each
/// case must compile and run, or be rejected with diagnostics. Never a panic, a `cc` failure,
/// or a crash. Returns the number of cases and a description of each bug. If `modular`, the types
/// and global consts come from another module, named as `defs::Point`.
fn matrix(dir: &Path, modular: bool) -> (usize, Vec<String>) {
    // Each expression is a template with `$0` and `$1` for its operands, and the type that
    // receives its value.
    let mut exprs: Vec<(String, Vec<&Kind>, &str)> = Vec::new();
    for op in BINARY {
        let logical = ["==", "!=", "<", "<=", ">", ">=", "&&", "||"].contains(&op);
        for l in &KINDS {
            for r in &KINDS {
                let ty = if logical { "bool" } else { l.ty };
                exprs.push((format!("($0) {op} ($1)"), vec![l, r], ty));
            }
        }
    }
    for op in UNARY {
        for k in &KINDS {
            exprs.push((format!("{op}($0)"), vec![k], k.ty));
        }
    }
    for op in CASTS {
        for k in &KINDS {
            for to in TARGETS {
                exprs.push((format!("($0) {op} {to}"), vec![k], to));
            }
        }
    }
    // getpid ignores its arguments, so any value is safe to pass.
    for k in &KINDS {
        exprs.push(("@syscall_x86_64(39, $0)".to_string(), vec![k], "isize"));
    }
    // Methods through a pointer to every kind, and on a value, which takes a pointer. `Point` and
    // `Box(i32)` define them.
    for k in &KINDS {
        exprs.push(("(&($0)).get()".to_string(), vec![k], "i32"));
        exprs.push(("($0).get()".to_string(), vec![k], "i32"));
    }
    // The memory builtins, with every kind where a type, a slice or a pointer goes. `by` holds
    // 32 bytes aligned for every type, so viewing them as any type succeeds.
    for k in &KINDS {
        exprs.push(("@sizeof($0)".to_string(), vec![k], "usize"));
        exprs.push(("@as_bytes($0)".to_string(), vec![k], "[u8]"));
        exprs.push(("@bytes_as(u8, $0)".to_string(), vec![k], "[u8]"));
        exprs.push(("@slice_from($0, 1)".to_string(), vec![k], "[i32]"));
    }
    for to in TARGETS {
        exprs.push((format!("@sizeof({to})"), Vec::new(), "usize"));
        exprs.push((format!("@alignof({to})"), Vec::new(), "usize"));
        let view = format!("@bytes_as({to}, @as_bytes(by[..]))");
        exprs.push((format!("{view}.len()"), Vec::new(), "usize"));
        exprs.push((format!("@as_bytes({view}).len()"), Vec::new(), "usize"));
    }
    let fill = |template: &str, operands: &[&Kind], at: fn(&Kind) -> &str| {
        let mut e = template.to_string();
        for (n, k) in operands.iter().enumerate() {
            e = e.replace(&format!("${n}"), at(k));
        }
        e
    };
    let body = |line: &str| {
        let src = format!(
            "{MATRIX_DECLS}run main() -> u8 {{\n{MATRIX_LOCALS}    {line}\n    return 0;\n}}\n"
        );
        (src, line.to_string())
    };
    // Each program, and the line that shows the case.
    let mut programs = Vec::new();
    // Compound assignment is a statement, so its target and value come from one context.
    let contexts: [fn(&Kind) -> &str; 3] = [|k| k.var, |k| k.local, |k| k.global];
    for op in COMPOUND {
        for l in &KINDS {
            for r in &KINDS {
                for at in contexts {
                    let (t, v) = (at(l), at(r));
                    programs.push(body(&format!("{t} {op} {v}; @debug({t});")));
                }
            }
        }
    }
    // A method that modifies the struct, through `*T` and `*const T`.
    for k in &KINDS {
        for at in contexts {
            let v = at(k);
            programs.push(body(&format!("(&({v})).bump(); @debug({v});")));
        }
    }
    for (template, operands, ty) in &exprs {
        let runtime = fill(template, operands, |k| k.var);
        let folded = fill(template, operands, |k| k.local);
        let global = fill(template, operands, |k| k.global);
        programs.push(body(&format!("@debug({runtime});")));
        programs.push(body(&format!("@debug({folded});")));
        programs.push(body(&format!("var r: {ty} = {runtime}; @debug(r);")));
        let line = format!("const R: {ty} = {global};");
        let src = format!(
            "{MATRIX_DECLS}{line}\nrun main() -> u8 {{\n    @debug(R);\n    return 0;\n}}\n"
        );
        programs.push((src, line));
    }
    // `boom(false)` succeeds, so a binary that compiles runs to the end.
    let fallible = |line: &str| {
        let src = format!(
            "{MATRIX_DECLS}run main() -> !u8 {{\n{MATRIX_LOCALS}    {line}\n    return 0;\n}}\n"
        );
        (src, line.to_string())
    };
    for template in ["try ($0)", "($0) catch $0", "($0)!", "boom(false) catch $0"] {
        for k in &KINDS {
            let ty = if template.starts_with("boom") {
                "i32"
            } else {
                k.ty
            };
            for at in contexts {
                let e = fill(template, &[k], at);
                programs.push(fallible(&format!("@debug({e});")));
                programs.push(fallible(&format!("var r: {ty} = {e}; @debug(r);")));
            }
            let line = format!("const R: {ty} = {};", fill(template, &[k], |k| k.global));
            let src = format!(
                "{MATRIX_DECLS}{line}\nrun main() -> u8 {{\n    @debug(R);\n    return 0;\n}}\n"
            );
            programs.push((src, line));
        }
    }
    if modular {
        for (src, _) in &mut programs {
            let rest = src
                .strip_prefix(MATRIX_DECLS)
                .expect("every case starts with them");
            *src = format!("use \"./defs.vz\";\n{}", qualify(rest));
        }
    }
    run_cases(dir, &programs, modular)
}

/// Every operator, compound assignment, cast and memory builtin inside a generic function, with `T`
/// bound to each type kind in turn, applied to parameters of type `T`.
fn generic_matrix(dir: &Path) -> (usize, Vec<String>) {
    let mut lines = Vec::new();
    for op in BINARY {
        lines.push(format!("@debug((x) {op} (y));"));
    }
    for op in UNARY {
        lines.push(format!("@debug({op}(x));"));
    }
    for op in COMPOUND {
        lines.push(format!("var t: T = x; t {op} y; @debug(t);"));
    }
    for op in CASTS {
        for to in TARGETS {
            lines.push(format!("@debug((x) {op} {to});"));
        }
    }
    lines.push("@debug((&x).get());".to_string());
    lines.push("var m: T = x; (&m).bump(); @debug(m);".to_string());
    lines.push("@debug(@sizeof(T));".to_string());
    lines.push("@debug(@alignof(T));".to_string());
    lines.push("@debug(@as_bytes(x).len());".to_string());
    lines.push("@debug(@slice_from(&x, 1).len());".to_string());
    lines.push(
        "var by: [u64, 4] = [0, ..]; @debug(@bytes_as(T, @as_bytes(by[..])).len());".to_string(),
    );
    let mut programs = Vec::new();
    // The literal kinds repeat the types of the others.
    for k in KINDS.iter().take(15) {
        for line in &lines {
            let src = format!(
                "{MATRIX_DECLS}fn generic(T: type, x: T, y: T) -> void {{\n    {line}\n}}\n\
                 run main() -> u8 {{\n{MATRIX_LOCALS}    generic({}, {}, {});\n    return 0;\n}}\n",
                k.ty, k.var, k.local
            );
            programs.push((src, format!("T = {}: {line}", k.ty)));
        }
    }
    run_cases(dir, &programs, false)
}

/// Compiles and runs each program, in parallel. Returns how many there are and, for each that
/// found a bug in vzc, its line and what went wrong.
fn run_cases(dir: &Path, programs: &[(String, String)], modular: bool) -> (usize, Vec<String>) {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let bugs = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for t in 0..threads {
            let bugs = &bugs;
            scope.spawn(move || {
                for (n, (src, line)) in programs.iter().enumerate().skip(t).step_by(threads) {
                    if let Err(e) = matrix_case(&dir.join(n.to_string()), src, modular) {
                        bugs.lock().unwrap().push(format!("{line}  =>  {e}"));
                    }
                }
            });
        }
    });
    let mut bugs = bugs.into_inner().unwrap();
    bugs.sort();
    (programs.len(), bugs)
}

fn matrix_case(dir: &Path, src: &str, modular: bool) -> Result<(), String> {
    fs::create_dir_all(dir).unwrap();
    if modular {
        let defs: String = MATRIX_DECLS.lines().map(|l| format!("pub {l}\n")).collect();
        fs::write(dir.join("defs.vz"), defs).unwrap();
    }
    let file = dir.join("case.vz");
    fs::write(&file, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(&file)
        .current_dir(dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("panicked") {
        let message = stderr.lines().nth(1).unwrap_or("").trim();
        return Err(format!("panic: {message}"));
    }
    if stderr.contains("cc failed") {
        return Err("cc failed".to_string());
    }
    if !out.status.success() {
        return match out.status.code() {
            Some(1) if stderr.contains(": error: ") => Ok(()),
            _ => Err(format!("vzc failed without an error: {}", out.status)),
        };
    }
    let run = Command::new(dir.join("case")).output().unwrap();
    let trapped = run.status.signal() == Some(SIGABRT)
        && String::from_utf8_lossy(&run.stderr).starts_with("vz: trap: ");
    if !run.status.success() && !trapped {
        return Err(format!("binary failed: {}", run.status));
    }
    Ok(())
}
