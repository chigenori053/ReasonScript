//! Turn a source file and named inputs into a relocatable runtime request.
use reasonscript_compiler_core::{compile, Diagnostic};
use serde_json::Value;
use std::{ffi::OsString, fs, path::PathBuf};

fn usage() -> Diagnostic {
    Diagnostic::new("CLI-0001", "usage: reason-compiler request FILE --entry NAME --inputs FILE [--allow-read] [--allow-write]", 1, 1)
}

fn read(path: PathBuf) -> Result<String, Diagnostic> {
    fs::read_to_string(&path)
        .map_err(|e| Diagnostic::new("IO-0001", format!("{}: {e}", path.display()), 1, 1))
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> Result<Value, Diagnostic> {
    let source = PathBuf::from(args.next().ok_or_else(usage)?);
    let (mut entry, mut inputs) = (None, None);
    let (mut allow_read, mut allow_write) = (false, false);
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--entry") if entry.is_none() => {
                entry = Some(
                    args.next()
                        .and_then(|v| v.into_string().ok())
                        .ok_or_else(usage)?,
                )
            }
            Some("--inputs") if inputs.is_none() => {
                inputs = Some(PathBuf::from(args.next().ok_or_else(usage)?))
            }
            Some("--allow-read") if !allow_read => allow_read = true,
            Some("--allow-write") if !allow_write => allow_write = true,
            _ => return Err(usage()),
        }
    }
    let entry = entry.ok_or_else(usage)?;
    let path = inputs.ok_or_else(usage)?;
    let program = compile(&read(source)?, true)?;
    reasonscript_compiler_core::request(program, &entry, &read(path)?, allow_read, allow_write)
}
