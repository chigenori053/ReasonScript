use crate::Diagnostic;
use serde_json::{json, Value};
fn input_error(message: &str) -> Diagnostic {
    Diagnostic::new("RTH-INPUT-001", message, 1, 1)
}

/// Bind a public entry and named JSON arguments without performing I/O.
pub fn request(
    program: Value,
    entry: &str,
    inputs: &str,
    allow_read: bool,
    allow_write: bool,
) -> Result<Value, Diagnostic> {
    execution_request(program, Some(entry), inputs, allow_read, allow_write)
}

pub fn execution_request(
    program: Value,
    entry: Option<&str>,
    inputs: &str,
    allow_read: bool,
    allow_write: bool,
) -> Result<Value, Diagnostic> {
    let inputs: serde_json::Map<String, Value> = serde_json::from_str(inputs)
        .map_err(|_| input_error("inputs must be a named JSON object"))?;
    let mut request = json!({
        "schema":"reasonscript-runtime-request/1.0", "request_id":"native-compiler",
        "operation":"execute",
        "context":{"resource_root":".", "numeric_mode":"compat-reference",
            "capabilities":{"filesystem_read":allow_read,"filesystem_write":allow_write,"network":false},
            "limits":{}, "trace":{"enabled":false}}
    });
    request["program"] = program;
    let Some(entry) = entry else {
        if !inputs.is_empty() {
            return Err(input_error("inputs require an entry"));
        }
        return Ok(request);
    };
    let program = &request["program"];
    let entries = program["input_abi"]["entries"]
        .as_object()
        .ok_or_else(|| input_error("missing input ABI"))?;
    let mut matching = entries.iter().filter(|(id, _)| {
        id.as_str() == entry
            || id.strip_prefix("fn.") == Some(entry)
            || id.rsplit("::").next() == Some(entry)
    });
    let Some((_, layout)) = matching.next() else {
        return Err(input_error("unknown public entry"));
    };
    if matching.next().is_some() {
        return Err(input_error("ambiguous public entry"));
    }
    // Leave nested type validation and admission limits to the runtime ABI.
    let params = layout["parameters"]
        .as_object()
        .ok_or_else(|| input_error("missing parameter layout"))?;
    if params.len() != inputs.len() || params.keys().any(|key| !inputs.contains_key(key)) {
        return Err(input_error("missing or unexpected input arguments"));
    }
    request["entry"] = json!(entry);
    request["inputs"] = Value::Object(inputs);
    Ok(request)
}
