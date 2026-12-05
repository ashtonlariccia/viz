mod ast;
mod codegen_c;
mod diag;
mod driver;
mod ir;
mod lexer;
mod load;
mod lower;
mod parser;
mod sema;
mod token;

use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.len() != 1 {
        eprintln!("usage: vzc file.vz");
        return ExitCode::FAILURE;
    }
    driver::run(Path::new(&args[0]))
}
