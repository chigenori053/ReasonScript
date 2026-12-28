#![forbid(unsafe_code)]
use reasonscript_compiler_core::{compile, tokenize, Diagnostic};
use serde_json::Value;
use std::{
    env,
    io::{self, Read},
    process::ExitCode,
};

fn run() -> Result<Value, Diagnostic> {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let command = command.as_deref().and_then(|arg| arg.to_str());
    if args.next().is_some() || !matches!(command, Some("tokens" | "lower" | "compile")) {
        return Err(Diagnostic::new(
            "CLI-0001",
            "usage: reason-compiler tokens|lower|compile < source.rsn",
            1,
            1,
        ));
    }
    let mut source = String::new();
    io::stdin()
        .read_to_string(&mut source)
        .map_err(|e| Diagnostic::new("IO-0001", e.to_string(), 1, 1))?;
    if command == Some("tokens") {
        return serde_json::to_value(tokenize(&source)?)
            .map_err(|e| Diagnostic::new("ICE-0001", e.to_string(), 1, 1));
    }
    compile(&source, command == Some("compile"))
}

fn main() -> ExitCode {
    match std::panic::catch_unwind(run)
        .unwrap_or_else(|_| Err(Diagnostic::new("ICE-0001", "internal compiler error", 1, 1)))
    {
        Ok(doc) if serde_json::to_writer(io::stdout().lock(), &doc).is_ok() => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(error) => {
            let _ = serde_json::to_writer(io::stdout().lock(), &error);
            ExitCode::FAILURE
        }
    }
}
