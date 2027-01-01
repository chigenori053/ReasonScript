//! Keep the IR decoder compatible in inference-only hosts. Never launch a
//! process or read a file in response to a program's call_vision instruction.
use crate::value::Value;
use crate::vm::RuntimeError;
use std::path::Path;

pub fn call(
    function_id: &str,
    _arguments: &[Value],
    _resource_root: &Path,
    _filesystem_read: bool,
    _filesystem_write: bool,
) -> Result<(Value, serde_json::Value), RuntimeError> {
    Err(RuntimeError::new(
        "VIS-RUN-001",
        format!("{function_id} requires a host built with the vision feature"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_vision_rejects_even_with_filesystem_access() {
        for name in ["vision.infer", "vision.build_ruo"] {
            let error = call(name, &[], Path::new("."), true, true).unwrap_err();
            assert_eq!(error.code, "VIS-RUN-001");
        }
    }
}
