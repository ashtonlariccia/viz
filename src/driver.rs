use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::diag::{Diagnostic, Severity};
use crate::{codegen_c, lexer, lower, parser, sema};

pub fn run(path: &Path) -> ExitCode {
    match compile(path) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprint!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn compile(path: &Path) -> Result<(), String> {
    let shown = path.display().to_string();
    if path.extension().is_none_or(|e| e != "vz") {
        return Err(format!("vzc: error: '{shown}' is not a .vz file\n"));
    }
    let src = fs::read_to_string(path)
        .map_err(|e| format!("vzc: error: cannot read '{shown}': {e}\n"))?;
    let mut diags = Vec::new();
    let tokens = lexer::lex(&src, &mut diags);
    report(&mut diags, &shown, &src)?;
    let mut ast = parser::parse(&src, &tokens, &mut diags);
    report(&mut diags, &shown, &src)?;
    sema::check(&mut ast, &mut diags);
    report(&mut diags, &shown, &src)?;
    let ir = lower::lower(&ast);
    let c = codegen_c::emit(&ir);

    let stem = path.file_stem().unwrap();
    let binary = PathBuf::from(stem);
    let mut c_file = stem.to_os_string();
    c_file.push(".vz.c");
    fs::write(&c_file, c).map_err(|e| {
        let name = Path::new(&c_file).display();
        format!("vzc: error: cannot write '{name}': {e}\n")
    })?;
    let status = Command::new("cc")
        // No FMA contraction, so runtime float math matches the compile-time folder.
        .args(["-std=c11", "-O2", "-ffp-contract=off", "-o"])
        .arg(&binary)
        .arg(&c_file)
        .status()
        .map_err(|e| format!("vzc: error: cannot run cc: {e}\n"))?;
    if !status.success() {
        return Err("vzc: error: cc failed\n".to_string());
    }
    Ok(())
}

/// Prints a phase's warnings, or fails with all its diagnostics if any is an error.
fn report(diags: &mut Vec<Diagnostic>, path: &str, src: &str) -> Result<(), String> {
    diags.sort_by_key(|d| d.span.start);
    let failed = diags.iter().any(|d| d.severity == Severity::Error);
    let text: String = diags.drain(..).map(|d| d.render(path, src)).collect();
    if failed {
        return Err(text);
    }
    eprint!("{text}");
    Ok(())
}
