//! Dispatches `tensor.*` IR calls to `reasonscript_tensor_core`.
//!
//! Implements the Phase 4 "Rust Tensor forward" subset (creation,
//! inspection, shape ops, broadcast binary ops, comparisons, elementwise
//! unary ops, reductions, dot/matmul/norm, cast, to_array/scalar, the
//! four `random_*` RNG functions, `.rstensor` load/save) plus the Phase 5
//! "Rust Autograd" subset: `parameter`/`detach`/`requires_grad`/`grad`,
//! and every op above that has a VJP on the Python side (all of them
//! except the comparisons, creation, inspection, RNG, and I/O ops, which
//! are non-differentiable or not float-producing) now tapes itself via
//! `TensorStore::insert_with_grad`. Phase 4 completion adds the remaining
//! indexing, shape, inference, convolution, and pooling operations and their
//! Python-compatible VJPs, so all 65 frozen Tensor Standard Functions are
//! dispatched natively. Optimizers
//! (`SGD`/`Momentum`/`Adam`/`AdamW`) live in a separate `optimizer.*`
//! namespace dispatched by the sibling `optimizer_dispatch` module, not
//! here -- see that module's doc comment.
//!
//! Argument handling: ReasonScript Tensor calls are always positional in
//! `.rsn` source (no keyword-argument syntax), so this mirrors each
//! Python method's positional parameter order and default values
//! exactly.

use std::cell::RefCell;
use std::rc::Rc;

use reasonscript_tensor_core::{
    autograd, ops, rng, Dtype, GradOp, NumericMode, TensorData, TensorStore,
};

use crate::value::Value;
use crate::vm::RuntimeError;

type VResult = Result<Value, RuntimeError>;

pub fn call(function_id: &str, args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    dispatch(
        function_id,
        args,
        store,
        #[cfg(feature = "gpu")]
        None,
    )
}

pub(crate) fn dispatch(
    function_id: &str,
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] gpu: Option<&crate::gpu::Session>,
) -> VResult {
    let name = function_id.strip_prefix("tensor.").unwrap_or(function_id);
    #[cfg(feature = "gpu")]
    if let Some(gpu) = gpu {
        if let Some(result) = try_gpu(gpu, name, &args, store)? {
            return Ok(result);
        }
        // These loader operations cannot observe pending floating-point
        // results. Preserve queue order across shuffled training steps.
        let loader = matches!(name, "random_normal" | "random_permutation")
            || (name == "narrow"
                && matches!(args.first(), Some(Value::Tensor(id))
                if store.borrow().entry(id).is_ok_and(|t| matches!(t.dtype,Dtype::I32|Dtype::I64) && !t.resident())));
        if !loader && (name != "grad" || !gpu.starting_backward()) {
            gpu.flush()?;
        }
    }
    match name {
        "create" => create(args, store),
        "zeros" => fill(args, store, 0.0),
        "ones" => fill(args, store, 1.0),
        "full" => full(args, store),
        "shape" => shape(args, store),
        "rank" => rank(args, store),
        "size" => size(args, store),
        "dtype" => dtype(args, store),
        "dimension" => dimension(args, store),
        "reshape" => reshape(args, store),
        "flatten" => flatten(args, store),
        "transpose" => transpose(args, store),
        "squeeze" => squeeze(args, store),
        "unsqueeze" => unsqueeze(args, store),
        "concat" => concat(args, store, false),
        "stack" => concat(args, store, true),
        "slice" => tensor_slice(args, store, false),
        "narrow" => tensor_slice(args, store, true),
        "gather" => gather(args, store),
        "add" => binary(args, store, "add", |a, b| a + b, None),
        "subtract" => binary(args, store, "subtract", |a, b| a - b, None),
        "multiply" => binary(args, store, "multiply", |a, b| a * b, None),
        "divide" => divide(args, store),
        "power" => binary(args, store, "power", |a, b| a.powf(b), None),
        "maximum" => binary(args, store, "maximum", f64::max, None),
        "minimum" => binary(args, store, "minimum", f64::min, None),
        "equal" => compare(args, store, |a, b| a == b),
        "not_equal" => compare(args, store, |a, b| a != b),
        "greater" => compare(args, store, |a, b| a > b),
        "greater_equal" => compare(args, store, |a, b| a >= b),
        "less" => compare(args, store, |a, b| a < b),
        "less_equal" => compare(args, store, |a, b| a <= b),
        "negate" => unary(args, store, "negate", |v| -v, None),
        "abs" => unary(args, store, "abs", f64::abs, None),
        "exp" => unary(args, store, "exp", f64::exp, None),
        "log" => unary(args, store, "log", f64::ln, None),
        "sqrt" => unary(args, store, "sqrt", f64::sqrt, None),
        "relu" => unary(args, store, "relu", |v| v.max(0.0), None),
        "sigmoid" | "tanh" | "gelu" | "leaky_relu" | "dropout" | "log_softmax"
        | "cross_entropy" | "clip" => {
            use reasonscript_tensor_core::neural::Activation::*;
            let input = tensor_id(&args, 0)?;
            let scalar = |i| required_f64(&args, i, None);
            let (op, count) = match name {
                "sigmoid" => (Sigmoid, 1),
                "tanh" => (Tanh, 1),
                "gelu" => (Gelu, 1),
                "leaky_relu" => (Leaky(scalar(1)?), 2),
                "clip" => (Clip(scalar(1)?, scalar(2)?), 3),
                "dropout" => (
                    Dropout(
                        scalar(1)?,
                        optional_bool(&args, 2, false)?,
                        required_i64(&args, 3, None)?,
                        required_i64(&args, 4, None)?,
                    ),
                    5,
                ),
                "cross_entropy" => (CrossEntropy(tensor_id(&args, 1)?.to_string()), 2),
                _ => (LogSoftmax, 1),
            };
            if args.len() != count {
                return Err(RuntimeError::new(
                    "RT-CALL-002",
                    "unexpected argument count",
                ));
            }
            Ok(Value::Tensor(
                op.apply(&mut store.borrow_mut(), &input)
                    .map_err(core_err)?
                    .into(),
            ))
        }
        "softmax" => softmax(args, store),
        "sum" => reduce(args, store, "sum", ops::ReduceOp::Sum),
        "mean" => reduce(args, store, "mean", ops::ReduceOp::Mean),
        "min" => reduce(args, store, "min", ops::ReduceOp::Min),
        "max" => reduce(args, store, "max", ops::ReduceOp::Max),
        "argmax" => arg_reduce(args, store, ops::ArgOp::Max),
        "argmin" => arg_reduce(args, store, ops::ArgOp::Min),
        "dot" => linalg_dot(args, store),
        "matmul" => linalg_matmul(args, store),
        "linear" => linear(args, store),
        "conv2d" => conv2d(args, store),
        "max_pool2d" => pool2d(args, store, true),
        "avg_pool2d" => pool2d(args, store, false),
        "norm" => norm(args, store),
        "cast" => cast(args, store),
        "to_array" => to_array(args, store),
        "scalar" => scalar(args, store),
        "random_uniform" => random_uniform(args, store),
        "random_normal" => random_normal(args, store),
        "random_bernoulli" => random_bernoulli(args, store),
        "random_permutation" => random_permutation(args, store),
        "load" => load(args, store),
        "save" => save(args, store),
        "parameter" => parameter(args, store),
        "detach" => detach(args, store),
        "requires_grad" => requires_grad(args, store),
        "grad" => grad(
            args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        ),
        _ => Err(RuntimeError::new(
            "RT-UNSUPPORTED-001",
            format!("{function_id}: not implemented in the Rust Tensor VM (Phase 4 scope)"),
        )),
    }
}

// ---- argument extraction -------------------------------------------------

pub(crate) fn arg(args: &[Value], index: usize) -> Option<&Value> {
    args.get(index)
}

fn tensor_id(args: &[Value], index: usize) -> Result<Rc<str>, RuntimeError> {
    match arg(args, index) {
        Some(Value::Tensor(id)) => Ok(id.clone()),
        Some(other) => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected a Tensor argument, got {}", other.type_name()),
        )),
        None => Err(RuntimeError::new("RT-CALL-002", "missing Tensor argument")),
    }
}

/// Like `tensor_id`, but for the handful of ops (the broadcast binary
/// ops and comparisons) that mirror Python's `_operand()`: a bare
/// scalar/array literal is silently promoted to a fresh, untracked
/// Tensor rather than requiring a Tensor handle. The promoted Tensor is
/// still a real store entry (needed so GradOp references stay valid),
/// it just never enters `requires_grad`, matching Python only ever
/// attributing a broadcast op's gradient back to operands that were
/// already a `TensorValueRef`.
pub(crate) fn operand_id(
    args: &[Value],
    index: usize,
    store: &RefCell<TensorStore>,
) -> Result<Rc<str>, RuntimeError> {
    match arg(args, index) {
        Some(Value::Tensor(id)) => Ok(id.clone()),
        Some(other) => {
            let json = crate::value::to_json(other);
            let (shape, flat, dtype) =
                reasonscript_tensor_core::json::shape_and_flat(&json).map_err(core_err)?;
            let id = store
                .borrow_mut()
                .insert(shape, dtype, flat)
                .map_err(core_err)?;
            Ok(Rc::from(id.as_str()))
        }
        None => Err(RuntimeError::new("RT-CALL-002", "missing Tensor argument")),
    }
}

pub(crate) fn as_f64(value: &Value) -> Result<f64, RuntimeError> {
    match value {
        Value::Int(v) => Ok(*v as f64),
        Value::Float(v) => Ok(*v),
        other => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected a number, got {}", other.type_name()),
        )),
    }
}

pub(crate) fn as_i64(value: &Value) -> Result<i64, RuntimeError> {
    match value {
        Value::Int(v) => Ok(*v),
        other => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected an Int, got {}", other.type_name()),
        )),
    }
}

fn as_str(value: &Value) -> Result<String, RuntimeError> {
    match value {
        Value::String(v) => Ok(v.to_string()),
        other => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected a String, got {}", other.type_name()),
        )),
    }
}

fn required_f64(args: &[Value], index: usize, default: Option<f64>) -> Result<f64, RuntimeError> {
    match arg(args, index) {
        Some(value) => as_f64(value),
        None => default.ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing argument")),
    }
}

fn required_i64(args: &[Value], index: usize, default: Option<i64>) -> Result<i64, RuntimeError> {
    match arg(args, index) {
        Some(value) => as_i64(value),
        None => default.ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing argument")),
    }
}

fn required_dtype(
    args: &[Value],
    index: usize,
    default: Option<&str>,
) -> Result<Dtype, RuntimeError> {
    let name = match arg(args, index) {
        Some(value) => as_str(value)?,
        None => default
            .ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing dtype argument"))?
            .to_string(),
    };
    Dtype::parse(&name).map_err(core_err)
}

fn as_shape(value: &Value) -> Result<Vec<usize>, RuntimeError> {
    match value {
        Value::Array(items) => items
            .borrow()
            .iter()
            .map(|item| Ok(as_i64(item)?.max(0) as usize))
            .collect(),
        other => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected a shape array, got {}", other.type_name()),
        )),
    }
}

fn as_i64_list(value: &Value) -> Result<Vec<i64>, RuntimeError> {
    match value {
        Value::Array(items) => items.borrow().iter().map(as_i64).collect(),
        other => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected an Int array, got {}", other.type_name()),
        )),
    }
}

fn optional_i64_list(
    args: &[Value],
    index: usize,
    default: Option<&[i64]>,
) -> Result<Option<Vec<i64>>, RuntimeError> {
    match arg(args, index) {
        None => Ok(default.map(ToOwned::to_owned)),
        Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(as_i64_list(value)?)),
    }
}

fn tensor_ids(args: &[Value], index: usize) -> Result<Vec<Rc<str>>, RuntimeError> {
    match arg(args, index) {
        Some(Value::Array(items)) => items
            .borrow()
            .iter()
            .map(|value| match value {
                Value::Tensor(id) => Ok(id.clone()),
                other => Err(RuntimeError::new(
                    "RT-CALL-005",
                    format!("expected a Tensor array, got {} element", other.type_name()),
                )),
            })
            .collect(),
        Some(other) => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected a Tensor array, got {}", other.type_name()),
        )),
        None => Err(RuntimeError::new("RT-CALL-002", "missing Tensor array")),
    }
}

fn optional_axis(args: &[Value], index: usize) -> Result<Option<i64>, RuntimeError> {
    match arg(args, index) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => Ok(Some(as_i64(value)?)),
    }
}

fn optional_axis_list(args: &[Value], index: usize) -> Result<Option<Vec<i64>>, RuntimeError> {
    match arg(args, index) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(_)) => Ok(Some(as_i64_list(arg(args, index).unwrap())?)),
        Some(value) => Ok(Some(vec![as_i64(value)?])),
    }
}

fn optional_bool(args: &[Value], index: usize, default: bool) -> Result<bool, RuntimeError> {
    match arg(args, index) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(RuntimeError::new(
            "RT-CALL-005",
            format!("expected a Bool, got {}", other.type_name()),
        )),
    }
}

pub(crate) fn core_err(error: reasonscript_tensor_core::TensorCoreError) -> RuntimeError {
    RuntimeError::new(&error.code, error.message)
}

fn json_to_value(json: serde_json::Value) -> Value {
    match json {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(v) => Value::Bool(v),
        serde_json::Value::Number(v) => {
            if let Some(i) = v.as_i64() {
                Value::Int(i)
            } else {
                Value::Float(v.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(v) => Value::String(Rc::from(v.as_str())),
        serde_json::Value::Array(items) => Value::Array(Rc::new(RefCell::new(
            items.into_iter().map(json_to_value).collect(),
        ))),
        serde_json::Value::Object(_) => Value::Null, // not used for Tensor results
    }
}

pub(crate) fn store_insert(
    store: &RefCell<TensorStore>,
    shape: Vec<usize>,
    dtype: Dtype,
    data: Vec<f64>,
) -> VResult {
    let id = store
        .borrow_mut()
        .insert(shape, dtype, data)
        .map_err(core_err)?;
    Ok(Value::Tensor(Rc::from(id.as_str())))
}

fn store_insert_grad(
    store: &RefCell<TensorStore>,
    shape: Vec<usize>,
    dtype: Dtype,
    data: Vec<f64>,
    op: GradOp,
) -> VResult {
    let id = store
        .borrow_mut()
        .insert_with_grad(shape, dtype, data, op)
        .map_err(core_err)?;
    Ok(Value::Tensor(Rc::from(id.as_str())))
}

pub(crate) fn fetch(store: &RefCell<TensorStore>, id: &str) -> Result<TensorData, RuntimeError> {
    store.borrow().get(id).cloned().map_err(core_err)
}

// ---- creation --------------------------------------------------------

fn create(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let data_value = arg(&args, 0)
        .ok_or_else(|| RuntimeError::new("RT-CALL-002", "tensor.create requires data"))?;
    let json = crate::value::to_json(data_value);
    let (shape, flat, inferred_dtype) =
        reasonscript_tensor_core::json::shape_and_flat(&json).map_err(core_err)?;
    let dtype = match arg(&args, 1) {
        Some(Value::Null) | None => inferred_dtype,
        Some(value) => Dtype::parse(&as_str(value)?).map_err(core_err)?,
    };
    store_insert(store, shape, dtype, flat)
}

fn fill(args: Vec<Value>, store: &RefCell<TensorStore>, value: f64) -> VResult {
    let shape_value =
        arg(&args, 0).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?;
    let shape = as_shape(shape_value)?;
    let dtype = required_dtype(&args, 1, Some("f32"))?;
    store
        .borrow()
        .check_output_shape(&shape, dtype)
        .map_err(core_err)?;
    let count = shape.iter().product();
    store_insert(store, shape, dtype, vec![value; count])
}

fn full(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let shape_value =
        arg(&args, 0).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?;
    let shape = as_shape(shape_value)?;
    let value = required_f64(&args, 1, None)?;
    let dtype = required_dtype(&args, 2, Some("f32"))?;
    store
        .borrow()
        .check_output_shape(&shape, dtype)
        .map_err(core_err)?;
    let count = shape.iter().product();
    store_insert(store, shape, dtype, vec![value; count])
}

// ---- inspection --------------------------------------------------------

fn shape(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensors = store.borrow();
    let tensor = tensors.entry(&tensor_id(&args, 0)?).map_err(core_err)?;
    Ok(Value::Array(Rc::new(RefCell::new(
        tensor
            .shape
            .iter()
            .map(|&size| Value::Int(size as i64))
            .collect(),
    ))))
}

fn rank(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensors = store.borrow();
    let tensor = tensors.entry(&tensor_id(&args, 0)?).map_err(core_err)?;
    Ok(Value::Int(tensor.shape.len() as i64))
}

fn size(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensors = store.borrow();
    let tensor = tensors.entry(&tensor_id(&args, 0)?).map_err(core_err)?;
    Ok(Value::Int(tensor.shape.iter().product::<usize>() as i64))
}

fn dtype(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensors = store.borrow();
    let tensor = tensors.entry(&tensor_id(&args, 0)?).map_err(core_err)?;
    Ok(Value::String(Rc::from(tensor.dtype.name())))
}

fn dimension(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensors = store.borrow();
    let tensor = tensors.entry(&tensor_id(&args, 0)?).map_err(core_err)?;
    let axis = required_i64(&args, 1, None)?;
    let normalized =
        reasonscript_tensor_core::shape::normalize_axis(axis, tensor.shape.len(), false)
            .map_err(core_err)?;
    Ok(Value::Int(tensor.shape[normalized] as i64))
}

// ---- shape ops --------------------------------------------------------

fn reshape(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let target = as_i64_list(
        arg(&args, 1).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?,
    )?;
    let input = tensor_id(&args, 0)?;
    let (shape, dtype, data) = ops::reshape(&tensor, &target).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::ShapePassthrough {
            input: input.to_string(),
        },
    )
}

fn flatten(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let input = tensor_id(&args, 0)?;
    let count = tensor.data.len() as i64;
    let (shape, dtype, data) = ops::reshape(&tensor, &[count]).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::ShapePassthrough {
            input: input.to_string(),
        },
    )
}

fn transpose(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let input = tensor_id(&args, 0)?;
    let axis_a = required_i64(&args, 1, Some(0))?;
    let axis_b = required_i64(&args, 2, Some(1))?;
    let (shape, dtype, data) = ops::transpose(&tensor, axis_a, axis_b).map_err(core_err)?;
    let normalized_a =
        reasonscript_tensor_core::shape::normalize_axis(axis_a, tensor.shape.len(), false)
            .map_err(core_err)?;
    let normalized_b =
        reasonscript_tensor_core::shape::normalize_axis(axis_b, tensor.shape.len(), false)
            .map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Transpose {
            input: input.to_string(),
            axis_a: normalized_a,
            axis_b: normalized_b,
        },
    )
}

fn squeeze(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let input = tensor_id(&args, 0)?;
    let axis = optional_axis(&args, 1)?;
    let (shape, dtype, data) = ops::squeeze(&tensor, axis).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::ShapePassthrough {
            input: input.to_string(),
        },
    )
}

fn unsqueeze(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let input = tensor_id(&args, 0)?;
    let axis = required_i64(&args, 1, None)?;
    let (shape, dtype, data) = ops::unsqueeze(&tensor, axis).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::ShapePassthrough {
            input: input.to_string(),
        },
    )
}

fn concat(args: Vec<Value>, store: &RefCell<TensorStore>, stack: bool) -> VResult {
    let inputs = tensor_ids(&args, 0)?;
    let tensors = inputs
        .iter()
        .map(|id| fetch(store, id))
        .collect::<Result<Vec<_>, _>>()?;
    let axis = required_i64(&args, 1, Some(0))?;
    let (shape, dtype, data) = if stack {
        ops::stack(&tensors, axis).map_err(core_err)?
    } else {
        ops::concat(&tensors, axis).map_err(core_err)?
    };
    let normalized_axis = reasonscript_tensor_core::shape::normalize_axis(
        axis,
        if stack {
            shape.len()
        } else {
            tensors[0].shape.len()
        },
        false,
    )
    .map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Concat {
            inputs: inputs.iter().map(ToString::to_string).collect(),
            axis: normalized_axis,
            stack,
        },
    )
}

fn tensor_slice(args: Vec<Value>, store: &RefCell<TensorStore>, narrow: bool) -> VResult {
    let input = tensor_id(&args, 0)?;
    let tensor = fetch(store, &input)?;
    let (starts, ends, axes, steps) = if narrow {
        let axis = required_i64(&args, 1, None)?;
        let start = required_i64(&args, 2, None)?;
        let length = required_i64(&args, 3, None)?;
        if length <= 0 {
            return Err(RuntimeError::new(
                "TSF-021",
                "narrow length must be positive",
            ));
        }
        (
            vec![start],
            vec![start + length],
            Some(vec![axis]),
            Some(vec![1]),
        )
    } else {
        let starts = as_i64_list(
            arg(&args, 1).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing starts"))?,
        )?;
        let ends = as_i64_list(
            arg(&args, 2).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing ends"))?,
        )?;
        let axes = optional_i64_list(&args, 3, None)?;
        let steps = optional_i64_list(&args, 4, None)?;
        (starts, ends, axes, steps)
    };
    let (shape, dtype, data) =
        ops::slice(&tensor, &starts, &ends, axes.as_deref(), steps.as_deref()).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Slice {
            input: input.to_string(),
            starts,
            ends,
            axes,
            steps,
        },
    )
}

fn gather(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let input = tensor_id(&args, 0)?;
    let indices = tensor_id(&args, 1)?;
    let source = fetch(store, &input)?;
    let index_tensor = fetch(store, &indices)?;
    let axis = required_i64(&args, 2, Some(0))?;
    let normalized_axis =
        reasonscript_tensor_core::shape::normalize_axis(axis, source.shape.len(), false)
            .map_err(core_err)?;
    let (shape, dtype, data) = ops::gather(&source, &index_tensor, axis).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Gather {
            input: input.to_string(),
            indices: indices.to_string(),
            axis: normalized_axis,
        },
    )
}

// ---- broadcast / elementwise --------------------------------------------

fn binary(
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    name: &str,
    op: impl Fn(f64, f64) -> f64 + Sync,
    result_dtype: Option<Dtype>,
) -> VResult {
    let left_id = operand_id(&args, 0, store)?;
    let right_id = operand_id(&args, 1, store)?;
    let left = fetch(store, &left_id)?;
    let right = fetch(store, &right_id)?;
    let (shape, dtype, data) = if store.borrow().numeric_mode() == NumericMode::NativeFast {
        ops::broadcast_binary_parallel(&left, &right, op, result_dtype).map_err(core_err)?
    } else {
        ops::broadcast_binary(&left, &right, op, result_dtype).map_err(core_err)?
    };
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Broadcast2 {
            name: name.to_string(),
            left: left_id.to_string(),
            right: right_id.to_string(),
        },
    )
}

/// Python's `float / 0.0` raises `ZeroDivisionError` at the moment of
/// computation (unlike IEEE-754 `f64` division, which silently produces
/// `inf`/`NaN`); `TensorRuntime.call()` catches that generically and
/// re-raises it as `TensorError("TSF-012", ...)`. Pre-checking for a
/// zero divisor and reporting the same TSF-012 reproduces that exactly,
/// rather than letting Rust silently compute `inf` and have the
/// finite-value check reject it as a different code (TSF-010).
fn divide(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let left_id = operand_id(&args, 0, store)?;
    let right_id = operand_id(&args, 1, store)?;
    let left = fetch(store, &left_id)?;
    let right = fetch(store, &right_id)?;
    if right.data.contains(&0.0) {
        return Err(RuntimeError::new(
            "TSF-012",
            "Tensor backend execution failed",
        ));
    }
    let (shape, dtype, data) = if store.borrow().numeric_mode() == NumericMode::NativeFast {
        ops::broadcast_binary_parallel(&left, &right, |a, b| a / b, None).map_err(core_err)?
    } else {
        ops::broadcast_binary(&left, &right, |a, b| a / b, None).map_err(core_err)?
    };
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Broadcast2 {
            name: "divide".to_string(),
            left: left_id.to_string(),
            right: right_id.to_string(),
        },
    )
}

fn compare(
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    op: impl Fn(f64, f64) -> bool,
) -> VResult {
    let left = fetch(store, &operand_id(&args, 0, store)?)?;
    let right = fetch(store, &operand_id(&args, 1, store)?)?;
    let (shape, dtype, data) = ops::comparison(&left, &right, op).map_err(core_err)?;
    store_insert(store, shape, dtype, data)
}

fn unary(
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    name: &str,
    op: impl Fn(f64) -> f64 + Sync,
    result_dtype: Option<Dtype>,
) -> VResult {
    let input = tensor_id(&args, 0)?;
    let tensor = fetch(store, &input)?;
    let (shape, dtype, data) = if store.borrow().numeric_mode() == NumericMode::NativeFast {
        ops::unary_parallel(&tensor, op, result_dtype)
    } else {
        ops::unary(&tensor, op, result_dtype)
    };
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Unary1 {
            name: name.to_string(),
            input: input.to_string(),
        },
    )
}

// ---- reduction --------------------------------------------------------

fn reduce(
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    name: &str,
    op: ops::ReduceOp,
) -> VResult {
    let input = tensor_id(&args, 0)?;
    let tensor = fetch(store, &input)?;
    let axis = optional_axis_list(&args, 1)?;
    let keep_dims = optional_bool(&args, 2, false)?;
    let axes = autograd::resolve_axes(axis.as_deref(), tensor.shape.len()).map_err(core_err)?;
    let (shape, dtype, data) = if store.borrow().numeric_mode() == NumericMode::NativeFast {
        ops::reduce_parallel(&tensor, axis.as_deref(), keep_dims, op).map_err(core_err)?
    } else {
        ops::reduce(&tensor, axis.as_deref(), keep_dims, op).map_err(core_err)?
    };
    let grad_op = match name {
        "sum" | "mean" => GradOp::Reduce {
            name: name.to_string(),
            input: input.to_string(),
            axes,
            keep_dims,
        },
        "min" | "max" => GradOp::MinMax {
            name: name.to_string(),
            input: input.to_string(),
            axes,
            keep_dims,
        },
        _ => unreachable!("reduce() only called for sum/mean/min/max"),
    };
    store_insert_grad(store, shape, dtype, data, grad_op)
}

fn arg_reduce(args: Vec<Value>, store: &RefCell<TensorStore>, op: ops::ArgOp) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let axis = optional_axis(&args, 1)?;
    let keep_dims = optional_bool(&args, 2, false)?;
    let (shape, dtype, data) = ops::arg_reduce(&tensor, axis, keep_dims, op).map_err(core_err)?;
    store_insert(store, shape, dtype, data)
}

// ---- linear algebra --------------------------------------------------------

fn linalg_dot(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let left_id = tensor_id(&args, 0)?;
    let right_id = tensor_id(&args, 1)?;
    let left = fetch(store, &left_id)?;
    let right = fetch(store, &right_id)?;
    let (shape, dtype, data) = ops::dot(&left, &right).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Dot {
            left: left_id.to_string(),
            right: right_id.to_string(),
        },
    )
}

fn linalg_matmul(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let left_id = tensor_id(&args, 0)?;
    let right_id = tensor_id(&args, 1)?;
    let left = fetch(store, &left_id)?;
    let right = fetch(store, &right_id)?;
    let (shape, dtype, data) = if store.borrow().numeric_mode() == NumericMode::NativeFast {
        ops::matmul_parallel(&left, &right).map_err(core_err)?
    } else {
        ops::matmul(&left, &right).map_err(core_err)?
    };
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::MatMul {
            left: left_id.to_string(),
            right: right_id.to_string(),
        },
    )
}

fn softmax(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let input = tensor_id(&args, 0)?;
    let tensor = fetch(store, &input)?;
    let axis = required_i64(&args, 1, Some(-1))?;
    let normalized_axis =
        reasonscript_tensor_core::shape::normalize_axis(axis, tensor.shape.len(), false)
            .map_err(core_err)?;
    let (shape, dtype, data) = ops::softmax(&tensor, axis).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Softmax {
            input: input.to_string(),
            axis: normalized_axis,
        },
    )
}

fn linear(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let left = tensor_id(&args, 0)?;
    let right = tensor_id(&args, 1)?;
    let bias = match arg(&args, 2) {
        None | Some(Value::Null) => None,
        Some(_) => Some(tensor_id(&args, 2)?),
    };
    let left_tensor = fetch(store, &left)?;
    let right_tensor = fetch(store, &right)?;
    let bias_tensor = bias.as_deref().map(|id| fetch(store, id)).transpose()?;
    let (shape, dtype, data) =
        ops::linear(&left_tensor, &right_tensor, bias_tensor.as_ref()).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Linear {
            left: left.to_string(),
            right: right.to_string(),
            bias: bias.map(|id| id.to_string()),
        },
    )
}

fn conv2d(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let input = tensor_id(&args, 0)?;
    let weight = tensor_id(&args, 1)?;
    let bias = match arg(&args, 2) {
        None | Some(Value::Null) => None,
        Some(_) => Some(tensor_id(&args, 2)?),
    };
    let stride = optional_i64_list(&args, 3, Some(&[1, 1]))?.unwrap_or_else(|| vec![1, 1]);
    let padding = optional_i64_list(&args, 4, Some(&[0, 0]))?.unwrap_or_else(|| vec![0, 0]);
    let dilation = optional_i64_list(&args, 5, Some(&[1, 1]))?.unwrap_or_else(|| vec![1, 1]);
    let groups = required_i64(&args, 6, Some(1))?;
    let source = fetch(store, &input)?;
    let kernel = fetch(store, &weight)?;
    let bias_tensor = bias.as_deref().map(|id| fetch(store, id)).transpose()?;
    let (shape, dtype, data) = ops::conv2d(
        &source,
        &kernel,
        bias_tensor.as_ref(),
        &stride,
        &padding,
        &dilation,
        groups,
    )
    .map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Conv2d {
            input: input.to_string(),
            weight: weight.to_string(),
            bias: bias.map(|id| id.to_string()),
            stride,
            padding,
            dilation,
            groups: groups as usize,
        },
    )
}

fn pool2d(args: Vec<Value>, store: &RefCell<TensorStore>, maximum: bool) -> VResult {
    let input = tensor_id(&args, 0)?;
    let source = fetch(store, &input)?;
    let kernel = as_i64_list(
        arg(&args, 1).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing kernel"))?,
    )?;
    let stride = optional_i64_list(&args, 2, None)?;
    let padding = optional_i64_list(&args, 3, Some(&[0, 0]))?.unwrap_or_else(|| vec![0, 0]);
    let count_include_pad = if maximum {
        false
    } else {
        optional_bool(&args, 4, false)?
    };
    let (shape, dtype, data) = ops::pool2d(
        &source,
        &kernel,
        stride.as_deref(),
        &padding,
        maximum,
        count_include_pad,
    )
    .map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Pool2d {
            input: input.to_string(),
            kernel,
            stride,
            padding,
            maximum,
            count_include_pad,
        },
    )
}

fn norm(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let input = tensor_id(&args, 0)?;
    let tensor = fetch(store, &input)?;
    let order = required_i64(&args, 1, Some(2))?;
    let (shape, dtype, data) = ops::norm(&tensor, order).map_err(core_err)?;
    store_insert_grad(
        store,
        shape,
        dtype,
        data,
        GradOp::Norm {
            input: input.to_string(),
            order,
        },
    )
}

// ---- conversion --------------------------------------------------------

fn cast(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let input = tensor_id(&args, 0)?;
    let tensor = fetch(store, &input)?;
    let dtype = required_dtype(&args, 1, None)?;
    store_insert_grad(
        store,
        tensor.shape.clone(),
        dtype,
        tensor.data.clone(),
        GradOp::ShapePassthrough {
            input: input.to_string(),
        },
    )
}

fn to_array(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    store
        .borrow()
        .check_inline_size(tensor.data.len())
        .map_err(core_err)?;
    Ok(json_to_value(reasonscript_tensor_core::json::nested_json(
        &tensor,
    )))
}

fn scalar(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let json = reasonscript_tensor_core::json::scalar_json(&tensor).map_err(core_err)?;
    Ok(json_to_value(json))
}

// ---- RNG --------------------------------------------------------

fn random_uniform(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let shape =
        as_shape(arg(&args, 0).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?)?;
    let low = required_f64(&args, 1, Some(0.0))?;
    let high = required_f64(&args, 2, Some(1.0))?;
    let seed = required_i64(&args, 3, Some(0))?;
    let stream = required_i64(&args, 4, Some(0))?;
    let dtype = required_dtype(&args, 5, Some("f32"))?;
    store
        .borrow()
        .check_output_shape(&shape, dtype)
        .map_err(core_err)?;
    let count = shape.iter().product();
    let data = rng::uniform(low, high, seed, stream, count).map_err(core_err)?;
    store_insert(store, shape, dtype, data)
}

fn random_normal(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let shape =
        as_shape(arg(&args, 0).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?)?;
    let mean = required_f64(&args, 1, Some(0.0))?;
    let std = required_f64(&args, 2, Some(1.0))?;
    let seed = required_i64(&args, 3, Some(0))?;
    let stream = required_i64(&args, 4, Some(0))?;
    let dtype = required_dtype(&args, 5, Some("f32"))?;
    store
        .borrow()
        .check_output_shape(&shape, dtype)
        .map_err(core_err)?;
    let count = shape.iter().product();
    let data = rng::normal(mean, std, seed, stream, count).map_err(core_err)?;
    store_insert(store, shape, dtype, data)
}

fn random_bernoulli(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let shape =
        as_shape(arg(&args, 0).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?)?;
    let probability = required_f64(&args, 1, Some(0.5))?;
    let seed = required_i64(&args, 2, Some(0))?;
    let stream = required_i64(&args, 3, Some(0))?;
    store
        .borrow()
        .check_output_shape(&shape, Dtype::Bool)
        .map_err(core_err)?;
    let count = shape.iter().product();
    let data = rng::bernoulli(probability, seed, stream, count).map_err(core_err)?;
    store_insert(store, shape, Dtype::Bool, data)
}

fn random_permutation(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let size = required_i64(&args, 0, None)?;
    let seed = required_i64(&args, 1, Some(0))?;
    let stream = required_i64(&args, 2, Some(0))?;
    if size > 0 {
        let count = usize::try_from(size)
            .map_err(|_| RuntimeError::new("TSF-003", "Tensor size overflow"))?;
        store
            .borrow()
            .check_output_shape(&[count], Dtype::I64)
            .map_err(core_err)?;
    }
    let data = rng::permutation(size, seed, stream).map_err(core_err)?;
    store_insert(store, vec![size.max(0) as usize], Dtype::I64, data)
}

// ---- I/O --------------------------------------------------------

fn load(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let raw_path =
        as_str(arg(&args, 0).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing path"))?)?;
    let path = store
        .borrow()
        .resolve_io_path(&raw_path, false)
        .map_err(core_err)?;
    let bytes = std::fs::read(&path).map_err(|error| {
        RuntimeError::new("TIO-003", format!("Tensor file cannot be read: {error}"))
    })?;
    let id = store.borrow_mut().insert_file(&bytes).map_err(core_err)?;
    Ok(Value::Tensor(Rc::from(id.as_str())))
}

fn save(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let tensor = fetch(store, &tensor_id(&args, 0)?)?;
    let raw_path =
        as_str(arg(&args, 1).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing path"))?)?;
    let overwrite = optional_bool(&args, 2, false)?;
    let path = store
        .borrow()
        .resolve_io_path(&raw_path, true)
        .map_err(core_err)?;
    if path.exists() && !overwrite {
        return Err(RuntimeError::new("TIO-005", "Tensor file already exists"));
    }
    use reasonscript_tensor_core::io;
    let half = tensor.dtype == Dtype::F32
        && std::env::var("REASONSCRIPT_TENSOR_SAVE_F16").as_deref() == Ok("1");
    let (payload, checksum) = if half {
        io::encode_half(&tensor).map_err(core_err)?
    } else {
        io::encode(&tensor)
    };
    store
        .borrow()
        .check_artifact_size(payload.len())
        .map_err(core_err)?;
    if let Some(parent) = std::path::Path::new(&path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| {
                RuntimeError::new("TIO-005", format!("atomic Tensor write failed: {error}"))
            })?;
        }
    }
    let temporary = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("tensor"),
        std::process::id()
    ));
    use std::io::Write;
    std::fs::File::create_new(&temporary)
        .and_then(|mut file| {
            let result = file.write_all(&payload);
            drop(file);
            let result = result.and_then(|_| std::fs::rename(&temporary, &path));
            if result.is_err() {
                let _ = std::fs::remove_file(&temporary);
            }
            result
        })
        .map_err(|error| {
            RuntimeError::new("TIO-005", format!("atomic Tensor write failed: {error}"))
        })?;
    let mut fields = std::collections::HashMap::new();
    fields.insert(
        "profile".to_string(),
        Value::String(Rc::from(if half { io::HALF_PROFILE } else { io::PROFILE })),
    );
    fields.insert(
        "path".to_string(),
        Value::String(Rc::from(raw_path.as_str())),
    );
    fields.insert("byte_size".to_string(), Value::Int(payload.len() as i64));
    fields.insert(
        "checksum".to_string(),
        Value::String(Rc::from(format!("sha256:{checksum}").as_str())),
    );
    Ok(Value::Struct(Rc::new(crate::value::StructValue {
        type_name: "TensorArtifactReceipt".to_string(),
        fields: RefCell::new(fields),
    })))
}

// ---- autograd (Phase 5) --------------------------------------------------

fn parameter(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let source_id = tensor_id(&args, 0)?;
    let tensor = fetch(store, &source_id)?;
    autograd::require_f32_or_f64(&tensor).map_err(core_err)?;
    let mut store_mut = store.borrow_mut();
    store_mut.autograd.drop_graph(&source_id);
    let id = store_mut
        .insert(tensor.shape, tensor.dtype, tensor.data)
        .map_err(core_err)?;
    store_mut.autograd.mark_parameter(&id);
    Ok(Value::Tensor(Rc::from(id.as_str())))
}

fn detach(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let source_id = tensor_id(&args, 0)?;
    let tensor = fetch(store, &source_id)?;
    // Deliberately plain `insert`, not `insert_with_grad`: detach breaks
    // the graph, matching Python's `detach()` (drops the source's graph
    // association and creates a fresh, untracked Tensor).
    store.borrow_mut().autograd.drop_graph(&source_id);
    store_insert(store, tensor.shape, tensor.dtype, tensor.data)
}

fn requires_grad(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let id = tensor_id(&args, 0)?;
    store.borrow().entry(&id).map_err(core_err)?;
    Ok(Value::Bool(store.borrow().autograd.is_tracked(&id)))
}

fn grad(
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] gpu: Option<&crate::gpu::Session>,
) -> VResult {
    let loss_id = tensor_id(&args, 0)?;
    let parameter_values = match arg(&args, 1) {
        Some(Value::Array(items)) => items.borrow().clone(),
        Some(other) => {
            return Err(RuntimeError::new(
                "RT-CALL-005",
                format!(
                    "tensor.grad requires an array of parameters, got {}",
                    other.type_name()
                ),
            ))
        }
        None => {
            return Err(RuntimeError::new(
                "RT-CALL-002",
                "tensor.grad requires parameters",
            ))
        }
    };
    if parameter_values.is_empty() {
        return Err(RuntimeError::new(
            "AD-003",
            "tensor.grad requires parameters",
        ));
    }
    let parameter_ids: Vec<Rc<str>> = parameter_values
        .iter()
        .map(|value| match value {
            Value::Tensor(id) => Ok(id.clone()),
            other => Err(RuntimeError::new(
                "RT-CALL-005",
                format!(
                    "tensor.grad parameter must be a Tensor, got {}",
                    other.type_name()
                ),
            )),
        })
        .collect::<Result<_, RuntimeError>>()?;
    let parameter_refs: Vec<&str> = parameter_ids.iter().map(|id| id.as_ref()).collect();

    let store_ref = store.borrow();
    #[cfg(feature = "gpu")]
    if let Some(session) = gpu.filter(|g| g.active().is_some()) {
        let device = session.active().unwrap();
        if let Some((buffers, commands)) = store_ref
            .autograd
            .device_grad(&store_ref, device, &loss_id, &parameter_refs)
            .map_err(core_err)?
        {
            session.backward(commands)?;
            drop(store_ref);
            let mut tensors = store.borrow_mut();
            let mut results = Vec::with_capacity(buffers.len());
            for (param, buffer) in parameter_refs.iter().zip(buffers) {
                let shape = tensors.entry(param).map_err(core_err)?.shape.clone();
                let id = tensors
                    .insert_buffer(shape, Dtype::F32, buffer, None)
                    .map_err(core_err)?;
                results.push(Value::Tensor(Rc::from(id)));
            }
            return Ok(Value::Array(Rc::new(RefCell::new(results))));
        }
    }
    #[cfg(feature = "gpu")]
    if let Some(session) = gpu {
        session.flush()?;
    }
    let gradients = store_ref
        .autograd
        .grad(&store_ref, &loss_id, &parameter_refs)
        .map_err(core_err)?;
    drop(store_ref);

    let mut results = Vec::with_capacity(gradients.len());
    for (shape, dtype, data) in gradients {
        results.push(store_insert(store, shape, dtype, data)?);
    }
    Ok(Value::Array(Rc::new(RefCell::new(results))))
}

/// Offload supported f32 tensors. CPU dispatch retains general broadcasting, scalar
/// promotion and diagnostics for invalid operands and matrix dimensions.
#[cfg(feature = "gpu")]
fn try_gpu(
    gpu: &crate::gpu::Session,
    name: &str,
    args: &[Value],
    store: &RefCell<TensorStore>,
) -> Result<Option<Value>, RuntimeError> {
    use reasonscript_tensor_gpu::{Bias, Op, Window};
    let Some(Value::Tensor(lhs)) = args.first() else {
        return Ok(None);
    };
    if matches!(
        name,
        "cast" | "parameter" | "detach" | "reshape" | "flatten"
    ) {
        gpu.checkpoint()?;
        let mut tensors = store.borrow_mut();
        let source = tensors.entry(lhs).map_err(core_err)?;
        if !matches!(source.dtype, Dtype::F32 | Dtype::F64) {
            return Ok(None);
        }
        let Some(buffer) = source.device_buffer().cloned() else {
            return Ok(None);
        };
        let shape = source.shape.clone();
        let id = if matches!(name, "reshape" | "flatten") {
            let dtype = source.dtype;
            let target = if name == "flatten" {
                vec![buffer.len()]
            } else {
                let dims = as_i64_list(
                    arg(args, 1)
                        .ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing shape"))?,
                )?;
                ops::reshape_shape(buffer.len(), &dims).map_err(core_err)?
            };
            tensors.insert_device(
                target,
                dtype,
                buffer,
                GradOp::ShapePassthrough {
                    input: lhs.to_string(),
                },
            )
        } else if name == "cast" {
            let dtype = required_dtype(args, 1, None)?;
            if dtype != Dtype::F32 {
                return Ok(None);
            }
            tensors.insert_device(
                shape,
                dtype,
                buffer,
                GradOp::ShapePassthrough {
                    input: lhs.to_string(),
                },
            )
        } else {
            let dtype = source.dtype;
            tensors.autograd.drop_graph(lhs);
            tensors.insert_buffer(shape, dtype, buffer, None)
        }
        .map_err(core_err)?;
        if name == "parameter" {
            tensors.autograd.mark_parameter(&id);
        }
        return Ok(Some(Value::Tensor(Rc::from(id))));
    }
    let rhs = match (name, args) {
        ("gather", [_, Value::Tensor(indices), ..]) => indices,
        ("narrow", _) => lhs,
        ("add" | "subtract" | "multiply" | "matmul", [_, Value::Tensor(rhs)]) => rhs,
        ("linear" | "conv2d", [_, Value::Tensor(rhs), ..]) => rhs,
        (
            "sum" | "mean" | "log" | "negate" | "relu" | "softmax" | "max_pool2d" | "avg_pool2d"
            | "transpose",
            _,
        ) => lhs,
        _ => return Ok(None),
    };
    let tensors = store.borrow();
    let a = tensors.entry(lhs).map_err(core_err)?;
    let b = tensors.entry(rhs).map_err(core_err)?;
    let index_slice = name == "narrow"
        && a.dtype == Dtype::I32
        && a.shape.len() == 1
        && a.device_buffer()
            .is_some_and(|t| t.is_permutation(a.shape[0]));
    if !index_slice && (a.dtype != Dtype::F32 || (name != "gather" && b.dtype != Dtype::F32)) {
        return Ok(None);
    }
    let (lhs, rhs, a, b) = if name == "add"
        && b.shape.len() == 2
        && a.shape != b.shape
        && Bias::new(&a.shape, b.shape[0], b.shape[1]).is_some()
    {
        (rhs, lhs, b, a)
    } else {
        (lhs, rhs, a, b)
    };
    let bias = match (name, args.get(2)) {
        ("linear" | "conv2d", Some(Value::Tensor(id))) => {
            let value = tensors.entry(id).map_err(core_err)?;
            if value.dtype != Dtype::F32 {
                return Ok(None);
            }
            Some((id, value))
        }
        ("linear" | "conv2d", None | Some(Value::Null)) => None,
        ("linear" | "conv2d", _) => return Ok(None),
        _ => None,
    };
    let left = lhs.to_string();
    let right = rhs.to_string();
    let (op, shape, grad) = match (name, a.shape.as_slice(), b.shape.as_slice()) {
        ("gather" | "narrow", [rows, rest @ ..], indices)
            if !tensors.autograd.is_tracked(lhs) && *rows > 0 && *rows <= 1 << 24 =>
        {
            let axis = if name == "gather" {
                required_i64(args, 2, Some(0))?
            } else {
                required_i64(args, 1, None)?
            };
            if axis != 0 && axis != -(a.shape.len() as i64) {
                return Ok(None);
            }
            let width = rest.iter().product();
            if name == "gather" {
                if !matches!(b.dtype, Dtype::I32 | Dtype::I64) {
                    return Ok(None);
                }
                let rows = *rows;
                // A permutation created by the device is validated by
                // construction. Avoid synchronizing just to check its range.
                if !b.device_buffer().is_some_and(|t| t.indices_in_range(rows)) && {
                    if b.device_buffer().is_some() {
                        gpu.flush()?;
                    }
                    tensors
                        .get(rhs)
                        .map_err(core_err)?
                        .data
                        .iter()
                        .any(|&i| i < -(rows as f64) || i >= rows as f64)
                } {
                    return Err(RuntimeError::new("TSF-022", "gather index is out of range"));
                }
                let mut shape = indices.to_vec();
                shape.extend_from_slice(rest);
                (
                    Op::GatherRows { rows, width },
                    shape,
                    GradOp::Gather {
                        input: left,
                        indices: right,
                        axis: 0,
                    },
                )
            } else {
                let start = required_i64(args, 2, None)?;
                let len = required_i64(args, 3, None)?;
                if start < 0 || len <= 0 || start > *rows as i64 || len > *rows as i64 - start {
                    return Ok(None);
                }
                let mut shape = a.shape.clone();
                shape[0] = len as usize;
                (
                    Op::BatchRows {
                        rows: *rows,
                        width,
                        start: start as usize,
                        len: len as usize,
                    },
                    shape,
                    GradOp::Slice {
                        input: left,
                        starts: vec![start],
                        ends: vec![start + len],
                        axes: Some(vec![0]),
                        steps: Some(vec![1]),
                    },
                )
            }
        }
        ("transpose", input, _) => {
            let axis_a = reasonscript_tensor_core::shape::normalize_axis(
                required_i64(args, 1, Some(0))?,
                input.len(),
                false,
            )
            .map_err(core_err)?;
            let axis_b = reasonscript_tensor_core::shape::normalize_axis(
                required_i64(args, 2, Some(1))?,
                input.len(),
                false,
            )
            .map_err(core_err)?;
            let (lo, hi) = (axis_a.min(axis_b), axis_a.max(axis_b));
            let dims = if lo == hi {
                [1, 1, 1, input.iter().product()]
            } else {
                [
                    input[lo],
                    input[lo + 1..hi].iter().product(),
                    input[hi],
                    input[hi + 1..].iter().product(),
                ]
            };
            let mut shape = input.to_vec();
            shape.swap(lo, hi);
            (
                Op::Transpose(dims),
                shape,
                GradOp::Transpose {
                    input: left,
                    axis_a,
                    axis_b,
                },
            )
        }
        ("conv2d", input, weight) => {
            let stride = optional_i64_list(args, 3, None)?.unwrap_or_else(|| vec![1, 1]);
            let padding = optional_i64_list(args, 4, None)?.unwrap_or_else(|| vec![0, 0]);
            let dilation = optional_i64_list(args, 5, None)?.unwrap_or_else(|| vec![1, 1]);
            let groups = required_i64(args, 6, Some(1))?;
            let output = ops::conv2d_shape(
                input,
                weight,
                bias.map(|(_, v)| v.shape.as_slice()),
                &stride,
                &padding,
                &dilation,
                groups,
            )
            .map_err(core_err)?;
            let groups = groups as usize;
            let window = Window {
                input: input.try_into().expect("validated NCHW"),
                output,
                kernel: [weight[2], weight[3]],
                stride: [stride[0] as usize, stride[1] as usize],
                padding: [padding[0] as usize, padding[1] as usize],
                dilation: [dilation[0] as usize, dilation[1] as usize],
            };
            (
                Op::Conv2d { window, groups },
                output.to_vec(),
                GradOp::Conv2d {
                    input: left,
                    weight: right,
                    bias: bias.map(|(id, _)| id.to_string()),
                    stride,
                    padding,
                    dilation,
                    groups,
                },
            )
        }
        ("max_pool2d" | "avg_pool2d", input, _) => {
            let maximum = name == "max_pool2d";
            let kernel = as_i64_list(
                arg(args, 1).ok_or_else(|| RuntimeError::new("RT-CALL-002", "missing kernel"))?,
            )?;
            let stride = optional_i64_list(args, 2, None)?;
            let padding = optional_i64_list(args, 3, None)?.unwrap_or_else(|| vec![0, 0]);
            let count_include_pad = !maximum && optional_bool(args, 4, false)?;
            let output = ops::pool2d_shape(
                input,
                a.dtype,
                &kernel,
                stride.as_deref(),
                &padding,
                maximum,
                count_include_pad,
            )
            .map_err(core_err)?;
            let step = stride.as_deref().unwrap_or(&kernel);
            let window = Window {
                input: input.try_into().expect("validated NCHW"),
                output,
                kernel: [kernel[0] as usize, kernel[1] as usize],
                stride: [step[0] as usize, step[1] as usize],
                padding: [padding[0] as usize, padding[1] as usize],
                dilation: [1, 1],
            };
            (
                Op::Pool2d {
                    window,
                    maximum,
                    include_pad: count_include_pad,
                },
                output.to_vec(),
                GradOp::Pool2d {
                    input: left,
                    kernel,
                    stride,
                    padding,
                    maximum,
                    count_include_pad,
                },
            )
        }
        ("relu" | "log" | "negate", input, _) => (
            match name {
                "log" => Op::Log,
                "negate" => Op::Negate,
                _ => Op::Relu,
            },
            input.to_vec(),
            GradOp::Unary1 {
                name: name.into(),
                input: left,
            },
        ),
        ("softmax", input, _) => {
            let requested = required_i64(args, 1, Some(-1))?;
            let axis =
                reasonscript_tensor_core::shape::normalize_axis(requested, input.len(), false)
                    .map_err(core_err)?;
            (
                Op::Softmax {
                    width: input[axis],
                    stride: input[axis + 1..].iter().product(),
                },
                input.to_vec(),
                GradOp::Softmax { input: left, axis },
            )
        }
        ("linear", &[m, k], &[inner, n]) if k == inner => {
            let op = if let Some((_, value)) = bias {
                let Some(layout) = Bias::new(&value.shape, m, n) else {
                    return Ok(None);
                };
                Op::Linear {
                    m,
                    k,
                    n,
                    bias: layout,
                }
            } else {
                Op::Matmul { m, k, n }
            };
            (
                op,
                vec![m, n],
                GradOp::Linear {
                    left,
                    right,
                    bias: bias.map(|(id, _)| id.to_string()),
                },
            )
        }
        ("add", &[m, n], y) if a.shape != b.shape => {
            let Some(layout) = Bias::new(y, m, n) else {
                return Ok(None);
            };
            (
                Op::BiasAdd { m, n, bias: layout },
                vec![m, n],
                GradOp::Broadcast2 {
                    name: name.into(),
                    left,
                    right,
                },
            )
        }
        ("sum" | "mean", input, _) if input.len() <= 8 => {
            let axis = optional_axis_list(args, 1)?;
            let keep_dims = optional_bool(args, 2, false)?;
            let axes = autograd::resolve_axes(axis.as_deref(), input.len()).map_err(core_err)?;
            let mut mask = 0u32;
            let mut width = 1;
            for &axis in &axes {
                if mask & (1 << axis) != 0 {
                    return Err(RuntimeError::new("TSF-005", "duplicate reduction axis"));
                }
                mask |= 1 << axis;
                width *= input[axis];
            }
            let shape = input
                .iter()
                .enumerate()
                .filter_map(|(d, &size)| {
                    if axes.contains(&d) {
                        keep_dims.then_some(1)
                    } else {
                        Some(size)
                    }
                })
                .collect();
            let mut dims = [0u32; 8];
            for (dest, &size) in dims.iter_mut().zip(input) {
                *dest = size as u32;
            }
            let mut rank = input.len();
            if (rank - axes.len()..rank).all(|d| axes.contains(&d)) {
                rank = 0;
                mask = 0;
            }
            (
                Op::Reduce {
                    width,
                    mean: name == "mean",
                    mask,
                    rank,
                    dims,
                },
                shape,
                GradOp::Reduce {
                    name: name.into(),
                    input: left,
                    axes,
                    keep_dims,
                },
            )
        }
        ("matmul", &[m, k], &[inner, n]) if inner == k => (
            Op::Matmul { m, k, n },
            vec![m, n],
            GradOp::MatMul { left, right },
        ),
        ("add" | "subtract" | "multiply", x, y) if x == y => (
            match name {
                "add" => Op::Add,
                "subtract" => Op::Subtract,
                _ => Op::Multiply,
            },
            x.to_vec(),
            GradOp::Broadcast2 {
                name: name.into(),
                left,
                right,
            },
        ),
        _ => return Ok(None),
    };
    let dtype = if index_slice {
        Dtype::I32
    } else if name == "mean" {
        Dtype::F64
    } else {
        Dtype::F32
    };
    tensors
        .check_output_shape(&shape, dtype)
        .map_err(core_err)?;
    let elements = shape.iter().product::<usize>();
    let extra = |t: &reasonscript_tensor_core::store::StoredTensor| {
        if t.resident() {
            0
        } else {
            t.shape.iter().product::<usize>()
        }
    };
    let bias_elements = bias
        .filter(|(id, _)| *id != lhs && *id != rhs)
        .map_or(0, |(_, v)| extra(v));
    let dataset = matches!(op, Op::BatchRows { .. } | Op::GatherRows { .. });
    let source = if dataset && a.packed_dataset() {
        0
    } else if dataset && gpu.active().is_some_and(|g| g.half_storage) {
        extra(a).div_ceil(2)
    } else {
        extra(a)
    };
    let bytes =
        4 * (elements + source + bias_elements + if lhs == rhs { 0 } else { extra(b) }) as u64;
    let Some(device) = gpu
        .select(
            op,
            elements,
            a.resident() || b.resident() || bias.is_some_and(|(_, v)| v.resident()),
            bytes,
        )
        .map_err(|e| RuntimeError::new("RT-GPU-002", e))?
    else {
        return Ok(None);
    };
    let first = if dataset {
        a.dataset(device)
    } else {
        a.upload(device)
    }
    .map_err(core_err)?;
    let (output, command) = device
        .prepare_with_bias(
            op,
            first,
            if lhs == rhs {
                first
            } else {
                b.upload(device).map_err(core_err)?
            },
            bias.map(|(_, v)| v.upload(device))
                .transpose()
                .map_err(core_err)?,
        )
        .map_err(|e| RuntimeError::new("RT-GPU-002", e))?;
    drop(tensors);
    let id = store
        .borrow_mut()
        .insert_device(shape, dtype, output, grad)
        .map_err(core_err)?;
    gpu.enqueue(command)?;
    Ok(Some(Value::Tensor(Rc::from(id))))
}

#[cfg(all(test, feature = "gpu"))]
mod gpu_tests {
    use super::*;
    use crate::gpu::Session;

    #[test]
    #[ignore = "requires hardware GPU"]
    fn gpu_index_windows_keep_only_the_original_range() {
        let session = Session::new(false).unwrap();
        let store = RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast));
        let order = crate::optimizer_dispatch::dispatch(
            "optimizer.training_shuffle",
            vec![Value::Int(11), Value::Int(157), Value::Int(3)],
            &store,
            Some(&session),
        )
        .unwrap();
        let run = |name: &str, args: Vec<Value>| dispatch(name, args, &store, Some(&session));
        let window = run(
            "narrow",
            vec![order.clone(), Value::Int(0), Value::Int(4), Value::Int(3)],
        )
        .unwrap();
        let Value::Tensor(ref id) = window else {
            panic!()
        };
        {
            let tensors = store.borrow();
            let t = tensors.entry(id).unwrap();
            assert_eq!(t.dtype, Dtype::I32);
            let b = t.device_buffer().unwrap();
            assert!(b.indices_in_range(11));
            assert!(!b.is_permutation(11));
            assert!(!b.indices_in_range(3));
        }
        let source = store
            .borrow_mut()
            .insert(vec![11], Dtype::F32, (0..11).map(|v| v as f64).collect())
            .unwrap();
        let Value::Tensor(data) = run(
            "gather",
            vec![Value::Tensor(source.into()), window.clone(), Value::Int(0)],
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(session.metrics()["readbacks"], 0);
        let Value::Tensor(id) = order else { panic!() };
        let tensors = store.borrow();
        assert_eq!(
            tensors.get(&data).unwrap().data,
            tensors.get(&id).unwrap().data[4..7]
        );
        drop(tensors);
        let short = store
            .borrow_mut()
            .insert(vec![1], Dtype::F32, vec![0.])
            .unwrap();
        assert!(run(
            "gather",
            vec![Value::Tensor(short.into()), window, Value::Int(0)]
        )
        .is_err());
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn lazy_readback_gradients_collection_and_finiteness() {
        let session = Session::new(false).unwrap();
        let store = RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast));
        let input = store
            .borrow_mut()
            .insert(vec![1], Dtype::F32, vec![3.])
            .unwrap();
        store.borrow_mut().autograd.mark_parameter(&input);
        let run = |name: &str, args: Vec<Value>| dispatch(name, args, &store, Some(&session));
        let square = run("multiply", vec![Value::Tensor(Rc::from(input.as_str())); 2]).unwrap();
        let loss = run("add", vec![square.clone(); 2]).unwrap();
        assert!(matches!(run("size", vec![loss.clone()]), Ok(Value::Int(1))));
        let Value::Tensor(id) = loss else { panic!() };
        store.borrow_mut().collect(&Default::default());
        assert_eq!(session.metrics()["uploads"], 1);
        assert_eq!(session.metrics()["readbacks"], 0);
        assert_eq!(session.metrics()["resident_bytes"], 12);
        {
            let tensors = store.borrow();
            assert_eq!(tensors.get(&id).unwrap().data, [18.]);
            assert_eq!(tensors.get(&id).unwrap().data, [18.]);
            assert_eq!(session.metrics()["readbacks"], 1);
            let grad = tensors.autograd.grad(&tensors, &id, &[&input]).unwrap();
            assert_eq!(grad[0].2, [12.]);
        }
        drop(store);
        assert_eq!(session.metrics()["resident_bytes"], 0);

        let mut tensors = TensorStore::with_numeric_mode(NumericMode::NativeFast);
        let large = tensors
            .insert(vec![3], Dtype::F32, vec![1., 1e30, 1e30])
            .unwrap();
        let err = dispatch(
            "multiply",
            vec![Value::Tensor(Rc::from(large)); 2],
            &RefCell::new(tensors),
            Some(&session),
        )
        .unwrap_err();
        assert_eq!(err.code, "TSF-010");
        assert!(err.message.ends_with("index 1"));
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn reductions_axes_gradients_and_shapes() {
        let session = Session::new(false).unwrap();
        let mut tensors = TensorStore::with_numeric_mode(NumericMode::NativeFast);
        let input = tensors
            .insert(
                vec![3, 5, 257],
                Dtype::F32,
                (0..3855).map(|i| (i % 17) as f64 - 8.).collect(),
            )
            .unwrap();
        tensors.autograd.mark_parameter(&input);
        let store = RefCell::new(tensors);
        let tensor = Value::Tensor(Rc::from(input.as_str()));
        let axes = |values: &[i64]| {
            Value::Array(Rc::new(RefCell::new(
                values.iter().copied().map(Value::Int).collect(),
            )))
        };
        for indices in [vec![0, -1], vec![0], vec![1], vec![2], vec![]] {
            for (name, op) in [("sum", ops::ReduceOp::Sum), ("mean", ops::ReduceOp::Mean)] {
                for keep in [true, false] {
                    let args = vec![tensor.clone(), axes(&indices), Value::Bool(keep)];
                    let Value::Tensor(id) = dispatch(name, args, &store, Some(&session)).unwrap()
                    else {
                        panic!()
                    };
                    let tensors = store.borrow();
                    let actual = tensors.get(&id).unwrap();
                    let (shape, dtype, data) =
                        ops::reduce(tensors.get(&input).unwrap(), Some(&indices), keep, op)
                            .unwrap();
                    assert_eq!(actual.shape, shape);
                    assert_eq!(actual.dtype, dtype);
                    for (&v, r) in actual.data.iter().zip(data) {
                        assert!((v - r).abs() < 1e-6);
                    }
                }
            }
        }
        let error = dispatch(
            "sum",
            vec![tensor.clone(), axes(&[0, -3])],
            &store,
            Some(&session),
        )
        .unwrap_err();
        assert_eq!(error.code, "TSF-005");
        let Value::Tensor(loss) = dispatch("mean", vec![tensor], &store, Some(&session)).unwrap()
        else {
            panic!()
        };
        let tensors = store.borrow();
        let grad = tensors.autograd.grad(&tensors, &loss, &[&input]).unwrap();
        assert_eq!(grad[0].2, vec![1. / 3855.; 3855]);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn fused_batch_preserves_intermediates_and_error_location() {
        let session = Session::new(false).unwrap();
        let store = RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast));
        let input = |v| {
            Value::Tensor(Rc::from(
                store
                    .borrow_mut()
                    .insert(vec![2], Dtype::F32, vec![1., v])
                    .unwrap(),
            ))
        };
        let record = |name: &str, line: u32, args| {
            let instruction = crate::ir::Instruction::Assign {
                target: "t".into(),
                target_slot: std::cell::Cell::new(0),
                expr: crate::ir::Expr::CallTensor {
                    function_id: name.into(),
                    arguments: vec![],
                    source_span: Some(serde_json::json!({"line":line})),
                },
            };
            session.begin(&instruction).unwrap();
            dispatch(name, args, &store, Some(&session)).unwrap()
        };
        let x = input(2.);
        let y = record("add", 1, vec![x.clone(); 2]);
        let z = record("multiply", 2, vec![x, y.clone()]);
        let sum = record("sum", 3, vec![z]);
        session.flush().unwrap();
        assert_eq!(session.metrics()["fused_pairs"], 1);
        assert_eq!(session.metrics()["batches"], 1);
        assert_eq!(session.metrics()["dispatches"], 2);
        let Value::Tensor(y) = y else { panic!() };
        let Value::Tensor(sum) = sum else { panic!() };
        assert_eq!(store.borrow().get(&y).unwrap().data, [2., 4.]);
        assert_eq!(store.borrow().get(&sum).unwrap().data, [10.]);
        let large = input(1e30);
        let first = record("add", 4, vec![large; 2]);
        let second = record("multiply", 5, vec![first; 2]);
        record("sum", 6, vec![second]);
        let error = session.flush().unwrap_err();
        assert_eq!(error.code, "TSF-010");
        assert_eq!(error.source_location.unwrap()["line"], 5);
        assert!(error.message.ends_with("index 1"));
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn neural_fusion_bias_layouts_and_gradients() {
        let session = Session::new(false).unwrap();
        let store = RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast));
        let make = |shape, data| {
            Value::Tensor(Rc::from(
                store.borrow_mut().insert(shape, Dtype::F32, data).unwrap(),
            ))
        };
        let read = |value: &Value| {
            fetch(&store, &tensor_id(std::slice::from_ref(value), 0).unwrap())
                .unwrap()
                .data
        };
        let record = |name: &str, args| {
            session
                .begin(&crate::ir::Instruction::Assign {
                    target: "t".into(),
                    target_slot: std::cell::Cell::new(0),
                    expr: crate::ir::Expr::CallTensor {
                        function_id: name.into(),
                        arguments: vec![],
                        source_span: None,
                    },
                })
                .unwrap();
            dispatch(name, args, &store, Some(&session)).unwrap()
        };
        let x = make(vec![2, 2], vec![1., -2., 0., 3.]);
        let w = make(vec![2, 3], vec![2., 0., -1., 1., 2., -3.]);
        let bias = make(vec![3], vec![0.5, 1., -2.]);
        let bias_id = tensor_id(std::slice::from_ref(&bias), 0).unwrap();
        store.borrow_mut().autograd.mark_parameter(&bias_id);
        let z = record("linear", vec![x.clone(), w.clone(), bias.clone()]);
        let h = record("relu", vec![z.clone()]);
        let loss = record("sum", vec![h.clone()]);
        session.flush().unwrap();
        assert_eq!(session.metrics()["dispatches"], 2);
        assert_eq!(read(&z), [0.5, -3., 3., 3.5, 7., -11.]);
        assert_eq!(read(&h), [0.5, 0., 3., 3.5, 7., 0.]);
        let Value::Tensor(id) = loss else { panic!() };
        let grad = store
            .borrow()
            .autograd
            .grad(&store.borrow(), &id, &[&bias_id])
            .unwrap();
        assert_eq!(grad[0].2, [2., 1., 1.]);
        let product = record("matmul", vec![x.clone(), w.clone()]);
        let added = record("add", vec![bias, product.clone()]);
        let active = record("relu", vec![added.clone()]);
        session.flush().unwrap();
        assert_eq!(session.metrics()["dispatches"], 3);
        assert_eq!(session.metrics()["linear_relu_fusions"], 2);
        assert_eq!(read(&product), [0., -4., 5., 3., 6., -9.]);
        assert_eq!(read(&active), read(&h));
        assert_eq!(read(&added), read(&z));
        for (shape, values) in [
            (vec![], vec![1.]),
            (vec![1, 3], vec![1., 2., 3.]),
            (vec![2, 1], vec![2., 4.]),
            (vec![2, 3], vec![1., 2., 3., 4., 5., 6.]),
        ] {
            let b = make(shape, values);
            let args = vec![x.clone(), w.clone(), b];
            let result = record("linear", args.clone());
            session.flush().unwrap();
            assert_eq!(read(&result), read(&call("linear", args, &store).unwrap()));
        }
        let bare = record("linear", vec![x, w, Value::Null]);
        session.flush().unwrap();
        assert_eq!(read(&bare), read(&product));
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn softmax_strided_extreme_and_non_power_of_two() {
        let session = Session::new(false).unwrap();
        let mut tensors = TensorStore::with_numeric_mode(NumericMode::NativeFast);
        let shape = vec![3, 513, 5];
        let data = (0..3 * 513 * 5)
            .map(|i| 10000. + (i % 113) as f64)
            .collect();
        let id = tensors.insert(shape, Dtype::F32, data).unwrap();
        let store = RefCell::new(tensors);
        let input = Value::Tensor(Rc::from(id.as_str()));
        for axis in [0, -2, -1] {
            let args = vec![input.clone(), Value::Int(axis)];
            let Value::Tensor(result) = dispatch("softmax", args, &store, Some(&session)).unwrap()
            else {
                panic!()
            };
            let tensors = store.borrow();
            let expected = ops::softmax(tensors.get(&id).unwrap(), axis).unwrap();
            let actual = tensors.get(&result).unwrap();
            for (&v, r) in actual.data.iter().zip(expected.2) {
                assert!(v.is_finite() && (v - r).abs() < 1e-6);
            }
            let sums = ops::reduce(actual, Some(&[axis]), false, ops::ReduceOp::Sum).unwrap();
            assert!(sums.2.iter().all(|v| (v - 1.).abs() < 1e-6));
        }
        let invalid = vec![input, Value::Int(3)];
        let cpu = call("softmax", invalid.clone(), &store).unwrap_err();
        let gpu = dispatch("softmax", invalid, &store, Some(&session)).unwrap_err();
        assert_eq!(cpu.code, gpu.code);
        assert_eq!(session.metrics()["dispatches"], 3);
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn spatial_boundaries_groups_and_axes() {
        let session = Session::new(false).unwrap();
        let store = RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast));
        let make = |shape, data| {
            Value::Tensor(Rc::from(
                store.borrow_mut().insert(shape, Dtype::F32, data).unwrap(),
            ))
        };
        let pair = |a, b| Value::Array(Rc::new(RefCell::new(vec![Value::Int(a), Value::Int(b)])));
        let x = make(
            vec![2, 4, 5, 7],
            (0..280).map(|i| -(i % 23 + 1) as f64).collect(),
        );
        let w = make(
            vec![6, 2, 2, 3],
            (0..72).map(|i| (i % 5) as f64 - 2.).collect(),
        );
        let b = make(vec![6], vec![0., 1., -1., 2., 3., 4.]);
        let check = |name: &str, args: Vec<Value>| {
            let before = session.metrics()["dispatches"].as_u64().unwrap();
            let gpu = dispatch(name, args.clone(), &store, Some(&session)).unwrap();
            let cpu = call(name, args, &store).unwrap();
            assert_eq!(session.metrics()["dispatches"], before + 1);
            let read = |v| fetch(&store, &tensor_id(&[v], 0).unwrap()).unwrap();
            let (actual, expected) = (read(gpu), read(cpu));
            assert_eq!(actual.shape, expected.shape);
            for (v, r) in actual.data.iter().zip(expected.data.iter()) {
                assert!((v - r).abs() < 3e-6, "{name}: {v} vs {r}");
            }
        };
        for bias in [b.clone(), Value::Null] {
            check(
                "conv2d",
                vec![
                    x.clone(),
                    w.clone(),
                    bias,
                    pair(2, 1),
                    pair(1, 2),
                    pair(2, 1),
                    Value::Int(2),
                ],
            );
        }
        for (a, b) in [(-1, 1), (2, 2), (0, 2), (1, -2)] {
            check("transpose", vec![x.clone(), Value::Int(a), Value::Int(b)]);
        }
        check(
            "max_pool2d",
            vec![x.clone(), pair(3, 2), pair(2, 1), pair(1, 1)],
        );
        for include in [false, true] {
            check(
                "avg_pool2d",
                vec![
                    x.clone(),
                    pair(3, 2),
                    Value::Null,
                    pair(1, 1),
                    Value::Bool(include),
                ],
            );
        }
        for (name, args) in [
            ("conv2d", vec![x.clone(), w, b]),
            ("max_pool2d", vec![x, pair(2, 2), Value::Null, pair(2, 2)]),
        ] {
            let cpu = call(name, args.clone(), &store).unwrap_err();
            assert_eq!(
                cpu.code,
                dispatch(name, args, &store, Some(&session))
                    .unwrap_err()
                    .code
            );
        }
    }

    #[test]
    #[ignore = "requires hardware GPU"]
    fn convolution_fusion_preserves_intermediate_and_bias_gradient() {
        let session = Session::new(false).unwrap();
        let store = RefCell::new(TensorStore::with_numeric_mode(NumericMode::NativeFast));
        let make = |shape, data| {
            Value::Tensor(Rc::from(
                store.borrow_mut().insert(shape, Dtype::F32, data).unwrap(),
            ))
        };
        let x = make(vec![1, 1, 2, 2], vec![-2., 1., 0., 3.]);
        let w = make(vec![1, 1, 1, 1], vec![2.]);
        let b = make(vec![1], vec![-1.]);
        let bias_id = tensor_id(std::slice::from_ref(&b), 0).unwrap();
        store.borrow_mut().autograd.mark_parameter(&bias_id);
        let record = |name: &str, args| {
            session
                .begin(&crate::ir::Instruction::Assign {
                    target: "t".into(),
                    target_slot: std::cell::Cell::new(0),
                    expr: crate::ir::Expr::CallTensor {
                        function_id: name.into(),
                        arguments: vec![],
                        source_span: None,
                    },
                })
                .unwrap();
            dispatch(name, args, &store, Some(&session)).unwrap()
        };
        let z = record("conv2d", vec![x, w, b]);
        let h = record("relu", vec![z.clone()]);
        let loss = record("sum", vec![h]);
        session.flush().unwrap();
        assert_eq!(session.metrics()["conv_relu_fusions"], 1);
        assert_eq!(
            fetch(&store, &tensor_id(&[z], 0).unwrap()).unwrap().data,
            [-5., 1., -1., 5.]
        );
        let Value::Tensor(id) = loss else { panic!() };
        let grad = store
            .borrow()
            .autograd
            .grad(&store.borrow(), &id, &[&bias_id])
            .unwrap();
        assert_eq!(grad[0].2, [2.]);
    }
}

#[cfg(all(test, feature = "gpu"))]
#[path = "training_tests.rs"]
mod training_tests;

/// Load one dataset shard and stage its successor for the next request.
/// File access and the digest of the entire current file are checked again
/// on consumption. A failed hint never masks errors on the normal load path.
pub(crate) fn stream(
    args: Vec<Value>,
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] session: Option<&crate::gpu::Session>,
) -> VResult {
    let current = store
        .borrow()
        .resolve_io_path(&as_str(&args[0])?, false)
        .map_err(core_err)?;
    let following = as_str(&args[1])?;
    let next = if following.is_empty() {
        None
    } else {
        Some(
            store
                .borrow()
                .resolve_io_path(&following, false)
                .map_err(core_err)?,
        )
    };
    #[cfg(feature = "gpu")]
    if let Some(g) = session.and_then(|s| s.active()).filter(|_| {
        store.borrow().numeric_mode() == reasonscript_tensor_core::NumericMode::NativeFast
    }) {
        use sha2::{Digest, Sha256};
        let data = std::fs::read(current.as_path()).map_err(|e| {
            RuntimeError::new("TIO-003", format!("Tensor file cannot be read: {e}"))
        })?;
        store
            .borrow()
            .check_artifact_size(data.len())
            .map_err(core_err)?;
        let id = if let Some((shape, t, original)) =
            g.take_file(&current, Sha256::digest(&data).into())
        {
            match original {
                Some(data) => store.borrow_mut().insert_prefetched(shape, data, t),
                None => store.borrow_mut().insert_buffer(shape, Dtype::F32, t, None),
            }
            .map_err(core_err)?
        } else {
            store.borrow_mut().insert_file(&data).map_err(core_err)?
        };
        if let Some(path) = next {
            if let Ok(meta) = path.metadata() {
                let size = meta.len();
                if meta.is_file() && store.borrow().check_artifact_size(size as usize).is_ok() {
                    g.prefetch(path.clone(), size, move || {
                        use std::io::Read;
                        let mut bytes = Vec::new();
                        std::fs::File::open(path)
                            .ok()?
                            .take(size + 1)
                            .read_to_end(&mut bytes)
                            .ok()?;
                        if bytes.len() as u64 != size {
                            return None;
                        }
                        let t = reasonscript_tensor_core::io::decode(&bytes).ok()?;
                        if t.dtype != Dtype::F32 {
                            return None;
                        }
                        Some((Sha256::digest(&bytes).into(), t.shape, t.data))
                    });
                }
            }
        }
        return Ok(Value::Tensor(Rc::from(id.as_str())));
    }
    let _ = (current, next);
    load(args, store)
}
