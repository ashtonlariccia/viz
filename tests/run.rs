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
        let mut files: Vec<PathBuf> = fs::read_dir(root.join(dir))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|e| e == "vz"))
            .collect();
        files.sort();
        for file in files {
            total += 1;
            let name = format!("{dir}/{}", file.file_name().unwrap().display());
            match run_test(&file, dir == "pass", &work.join(dir)) {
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
    fs::remove_dir_all(&work).unwrap();
    println!("\n{} passed, {failed} failed", total - failed);
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_test(file: &Path, pass: bool, work: &Path) -> Result<(), String> {
    let src = fs::read_to_string(file).unwrap();
    let mut exit_code = None;
    let mut trap = false;
    let mut stdout = None;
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
        } else if let Some(line) = header.strip_prefix("stdout:") {
            let out: &mut String = stdout.get_or_insert_default();
            out.push_str(line.trim());
            out.push('\n');
        } else if let Some(at) = header.strip_prefix("error:") {
            want.push(format!("error {}", at.trim()));
        } else if let Some(at) = header.strip_prefix("warning:") {
            want.push(format!("warning {}", at.trim()));
        }
    }
    let expects_error = want.iter().any(|w| w.starts_with("error "));
    if pass && (exit_code.is_some() == trap || expects_error) {
        return Err("pass test needs exactly one of 'expect:' or 'trap', and no 'error:'".into());
    }
    if !pass && (!expects_error || exit_code.is_some() || trap || stdout.is_some()) {
        return Err("fail test needs 'error:', and no 'expect:', 'trap' or 'stdout:'".into());
    }

    let stem = file.file_stem().unwrap();
    let dir = work.join(stem);
    fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vzc"))
        .arg(file)
        .current_dir(&dir)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let path = file.to_str().unwrap();
    let mut got: Vec<String> = stderr.lines().filter_map(|l| location(l, path)).collect();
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

/// Turns `path:3:14: error: ...` into `error 3:14`.
fn location(line: &str, path: &str) -> Option<String> {
    let rest = line.strip_prefix(path)?.strip_prefix(':')?;
    let mut parts = rest.splitn(4, ':');
    let line = parts.next()?;
    let col = parts.next()?;
    let kind = parts.next()?.trim();
    Some(format!("{kind} {line}:{col}"))
}
