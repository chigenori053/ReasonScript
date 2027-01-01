#![forbid(unsafe_code)]
use reasonscript_compiler_core::{compile, compile_sources, tokenize, Diagnostic};
mod request;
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
    if command == Some("request") {
        return request::run(args);
    }
    if (command == Some("tokens") && args.len() > 0)
        || !matches!(command, Some("tokens" | "lower" | "compile"))
    {
        return Err(Diagnostic::new(
            "CLI-0001",
            "usage: reason-compiler tokens|lower|compile < source.rsn OR reason-compiler lower|compile FILE... OR reason-compiler request FILE --entry NAME --inputs FILE [--allow-read] [--allow-write]",
            1,
            1,
        ));
    }
    if args.len() > 0 {
        let sources = args
            .map(|path| {
                std::fs::read_to_string(&path).map_err(|e| {
                    Diagnostic::new("IO-0001", format!("{}: {e}", path.to_string_lossy()), 1, 1)
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        return compile_sources(
            &sources.iter().map(String::as_str).collect::<Vec<_>>(),
            command == Some("compile"),
        );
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
