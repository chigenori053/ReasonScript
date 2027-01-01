//! Turn a source file and named inputs into a relocatable runtime request.
use reasonscript_compiler_core::{compile, Diagnostic};
use serde_json::{json, Value};
use std::{ffi::OsString, fs, path::PathBuf};

fn usage() -> Diagnostic {
    Diagnostic::new("CLI-0001", "usage: reason-compiler request FILE --entry NAME --inputs FILE [--allow-read] [--allow-write]", 1, 1)
}

fn input_error(message: &str) -> Diagnostic {
    Diagnostic::new("RTH-INPUT-001", message, 1, 1)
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
    let entries = program["input_abi"]["entries"]
        .as_object()
        .ok_or_else(|| input_error("missing input ABI"))?;
    let mut matching = entries.iter().filter(|(id, _)| {
        id.as_str() == entry
            || id.strip_prefix("fn.") == Some(&entry)
            || id.rsplit("::").next() == Some(&entry)
    });
    let Some((_, layout)) = matching.next() else {
        return Err(input_error("unknown public entry"));
    };
    if matching.next().is_some() {
        return Err(input_error("ambiguous public entry"));
    }
    let inputs: serde_json::Map<String, Value> = serde_json::from_str(&read(path)?)
        .map_err(|_| input_error("inputs must be a named JSON object"))?;
    // Leave nested type validation and admission limits to the runtime ABI.
    let params = layout["parameters"]
        .as_object()
        .ok_or_else(|| input_error("missing parameter layout"))?;
    if params.len() != inputs.len() || params.keys().any(|key| !inputs.contains_key(key)) {
        return Err(input_error("missing or unexpected input arguments"));
    }
    Ok(json!({
        "schema":"reasonscript-runtime-request/1.0", "request_id":"native-compiler",
        "operation":"execute", "program":program, "entry":entry, "inputs":inputs,
        "context":{"resource_root":".", "numeric_mode":"compat-reference",
            "capabilities":{"filesystem_read":allow_read,"filesystem_write":allow_write,"network":false},
            "limits":{}, "trace":{"enabled":false}}
    }))
}
