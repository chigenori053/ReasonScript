//! Embed the same limit registry used by the manifest and wire validators.
use serde_json::Value;
use std::sync::OnceLock;

fn registry() -> &'static serde_json::Map<String, Value> {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA
        .get_or_init(|| {
            serde_json::from_str(include_str!(
                "../../../../schemas/runtime_request.schema.json"
            ))
            .expect("valid runtime request schema")
        })
        .pointer("/properties/context/properties/limits/properties")
        .and_then(Value::as_object)
        .expect("limit registry")
}

// JSON Schema considers 1.0 integral. Compare against the exclusive u64
// boundary before the cast, which would otherwise saturate on overflow.
fn integer(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let n = value.as_f64()?;
        (n >= 0. && n < (u64::MAX as f64) && n.fract() == 0.).then_some(n as u64)
    })
}

pub(super) fn resolve(raw: &Value) -> Result<Value, String> {
    let supplied = raw.as_object().ok_or("limits must be an object")?;
    let specs = registry();
    for key in supplied.keys() {
        if !specs.contains_key(key) {
            return Err(format!("unknown runtime limit: {key}"));
        }
    }
    let mut resolved = serde_json::Map::new();
    for (key, spec) in specs {
        let value = match supplied.get(key) {
            None => spec["default"].clone(),
            Some(value) => {
                let min = spec["minimum"].as_u64().unwrap();
                let max = spec["maximum"].as_u64().unwrap();
                integer(value)
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| format!("{key} must be an integer in {min}..={max}"))?
                    .into()
            }
        };
        resolved.insert(key.clone(), value);
    }
    Ok(Value::Object(resolved))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reasonscript_computation_ir::{
        foundation_dispatch, input_abi, TensorPolicy, DEFAULT_MAX_CALL_DEPTH,
        DEFAULT_MAX_LOOP_ITERATIONS,
    };
    use serde_json::json;

    #[test]
    fn schema_defaults_match_direct_vm_callers() {
        let resolved = resolve(&json!({})).unwrap();
        let tensor = TensorPolicy::default();
        let input = input_abi::InputLimits::default();
        let expected = json!({
            "max_call_depth": DEFAULT_MAX_CALL_DEPTH,
            "max_loop_iterations": DEFAULT_MAX_LOOP_ITERATIONS,
            "max_input_elements": input.max_elements,
            "max_input_bytes": input.max_bytes,
            "max_rank": tensor.max_rank,
            "max_elements": tensor.max_elements,
            "max_tensor_bytes": tensor.max_tensor_bytes,
            "max_live_tensors": tensor.max_live_tensors,
            "max_shape_dimension": tensor.max_shape_dimension,
            "max_artifact_bytes": tensor.max_artifact_bytes,
            "inline_elements": tensor.inline_elements,
            "max_autograd_nodes": tensor.max_autograd_nodes,
            "max_saved_tensor_bytes": tensor.max_saved_tensor_bytes,
            "max_sequence_elements": foundation_dispatch::DEFAULT_MAX_SEQUENCE_ELEMENTS,
            "max_artifact_text_bytes": foundation_dispatch::DEFAULT_MAX_ARTIFACT_TEXT_BYTES,
        });
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(resolved.get(key), Some(value), "{key}");
        }
        assert_eq!(
            registry()["max_input_elements"]["maximum"],
            input_abi::MAX_INPUT_ELEMENTS
        );
        assert_eq!(
            registry()["max_input_bytes"]["maximum"],
            input_abi::MAX_INPUT_BYTES
        );
    }

    #[test]
    fn timing_normalization_does_not_touch_user_values() {
        let mut metadata = json!({
            "runtime_metrics": {"gpu": {"initialization_us": 10000, "kernel_ns": [], "wait_ms": 1, "dispatches": 1}},
            "trace": [{"initialization_us": 9999}]
        });
        crate::suppress_timing_metrics(&mut metadata);
        assert_eq!(metadata["runtime_metrics"]["gpu"], json!({"dispatches": 1}));
        assert_eq!(metadata["trace"][0]["initialization_us"], 9999);
    }
}
