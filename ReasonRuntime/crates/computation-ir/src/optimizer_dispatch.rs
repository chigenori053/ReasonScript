//! Optimizer updates return untracked tensors. Checkpoint operations also
//! handle tensor arrays, loader metadata and resident training state.

use std::cell::RefCell;

use reasonscript_tensor_core::{ops, Dtype, TensorData, TensorStore};

use crate::tensor_dispatch::{arg, as_f64, core_err, fetch, operand_id, store_insert};
use crate::value::Value;
use crate::vm::RuntimeError;

#[path = "adam_checkpoint.rs"]
mod adam_checkpoint;
#[path = "normalization.rs"]
mod normalization;
#[path = "sampling.rs"]
mod sampling;
#[cfg(feature = "gpu")]
pub use adam_checkpoint::{finish_request, release_worker};

type VResult = Result<Value, RuntimeError>;

/// Every internal helper below indexes `args` positionally (directly, or
/// through `fetch_operand`/`required_scalar`/`required_step`, or -- for
/// `momentum`/`adam`/`adamw` -- by cloning specific positions into a
/// reconstructed slice for a shared sub-computation). None of that
/// indexing is bounds-checked on its own, so this upfront count check
/// (mirroring Python's `TensorRuntime._OPTIMIZER_ARGUMENT_COUNTS`) is
/// load-bearing: without it, a short `arguments` list -- unreachable
/// from real `.rsn` source (`frontend/tensor/optimizers.py` enforces
/// the exact count before lowering) but reachable from hand-built IR,
/// e.g. in a test -- would panic on a slice index out of range instead
/// of returning a normal `OPT-002` error.
const ARGUMENT_COUNTS: &[(&str, usize)] = &[
    ("training_batch_norm", 4),
    ("training_dropout", 4),
    ("training_stream", 2),
    ("training_shuffle", 3),
    ("training_uniform", 3),
    ("training_augment", 5),
    ("running_stats", 3),
    ("inference_batch_norm", 5),
    ("fold_batch_norm", 6),
    ("learning_rate", 3),
    ("save_best", 4),
    ("training_image", 7),
    ("training_checkpoint", 4),
    ("training_restore", 1),
    ("training_keep", 4),
    ("training_resume", 0),
    ("adamw_checkpoint", 2),
    ("adamw_restore", 1),
    ("sgd", 3),
    ("train_conv_adamw", 9),
    ("train_mse_sgd", 5),
    ("microbatch_size", 3),
    ("accumulate", 3),
    ("momentum_velocity", 3),
    ("momentum", 5),
    ("adam_moment1", 3),
    ("adam_moment2", 3),
    ("adam", 9),
    ("adamw", 10),
];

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
    let name = function_id
        .strip_prefix("optimizer.")
        .unwrap_or(function_id);
    let Some(&(_, expected)) = ARGUMENT_COUNTS
        .iter()
        .find(|(candidate, _)| *candidate == name)
    else {
        return Err(RuntimeError::new(
            "OPT-001",
            format!("unknown Optimizer function: {function_id}"),
        ));
    };
    if args.len() != expected {
        return Err(RuntimeError::new(
            "OPT-002",
            format!("Optimizer function argument count mismatch: {function_id} expects {expected}"),
        ));
    }
    if name == "learning_rate" {
        let invalid = || RuntimeError::new("OPT-003", "invalid learning rate schedule");
        let [Value::Int(done), Value::Array(boundaries), Value::Array(rates)] = args.as_slice()
        else {
            return Err(invalid());
        };
        let boundaries = boundaries.borrow();
        let rates = rates.borrow();
        if *done < 0 || rates.len() != boundaries.len() + 1 {
            return Err(invalid());
        }
        let mut previous = 0;
        let mut index = 0;
        for item in boundaries.iter() {
            let Value::Int(at) = item else {
                return Err(invalid());
            };
            if *at <= previous {
                return Err(invalid());
            }
            previous = *at;
            index += usize::from(*done >= *at);
        }
        for rate in rates.iter() {
            let r = as_f64(rate).map_err(|_| invalid())?;
            if !r.is_finite() || r <= 0. {
                return Err(invalid());
            }
        }
        return Ok(Value::Float(as_f64(&rates[index])?));
    }
    if name == "save_best" {
        let score = required_scalar(&args, 2)?;
        let best = required_scalar(&args, 3)?;
        if !score.is_finite() || !best.is_finite() {
            return Err(RuntimeError::new("OPT-003", "invalid validation score"));
        }
        if score > best {
            #[cfg(feature = "gpu")]
            if let Some(s) = gpu {
                s.flush()?;
            }
            crate::tensor_dispatch::dispatch(
                "save",
                vec![args[0].clone(), args[1].clone(), Value::Bool(true)],
                store,
                #[cfg(feature = "gpu")]
                gpu,
            )?;
        }
        return Ok(Value::Float(score.max(best)));
    }
    if matches!(
        name,
        "running_stats" | "inference_batch_norm" | "fold_batch_norm"
    ) {
        return normalization::run(
            name,
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if name == "training_batch_norm" {
        return batch_norm(
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if name == "training_dropout" {
        let mask = sampling::run(
            name,
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        )?;
        return crate::tensor_dispatch::dispatch(
            "multiply",
            vec![args[0].clone(), mask],
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if name == "training_stream" {
        return crate::tensor_dispatch::stream(
            args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if matches!(
        name,
        "training_shuffle" | "training_uniform" | "training_augment" | "training_image"
    ) {
        return sampling::run(
            name,
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if matches!(
        name,
        "adamw_checkpoint"
            | "adamw_restore"
            | "training_checkpoint"
            | "training_restore"
            | "training_keep"
            | "training_resume"
    ) {
        return adam_checkpoint::run(
            name,
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if name == "train_conv_adamw" {
        return train_conv_adamw(
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if name == "train_mse_sgd" {
        return train_mse_sgd(
            &args,
            store,
            #[cfg(feature = "gpu")]
            gpu,
        );
    }
    if name == "microbatch_size" {
        let tensors = store.borrow();
        let shape = |i: usize| {
            let Value::Tensor(id) = &args[i] else {
                return Err(RuntimeError::new("OPT-003", "expected Tensor"));
            };
            Ok(tensors.entry(id).map_err(core_err)?.shape.as_slice())
        };
        let (x, y, w) = (shape(0)?, shape(1)?, shape(2)?);
        if x.is_empty() || y.is_empty() || x[0] == 0 || x[0] != y[0] {
            return Err(RuntimeError::new(
                "OPT-003",
                "expected matching nonempty sample axes",
            ));
        }
        let budget = std::env::var("REASONSCRIPT_MICROBATCH_BYTES")
            .ok()
            .filter(|s| s.len() <= 19 && s.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(64 << 20)
            .min(512 << 20);
        #[cfg(feature = "gpu")]
        let budget = if let Some(g) = gpu.and_then(|s| s.active()) {
            budget.min(
                reasonscript_tensor_gpu::RESIDENT_LIMIT
                    .saturating_sub(g.resident_bytes() + g.graph_bytes() + g.cache_bytes.get()),
            )
        } else {
            budget
        };
        // Estimate six input-sized and ten target-sized f32 workspaces,
        // plus eight parameter-sized buffers for gradients, state and retry.
        let count = |dims: &[usize]| dims.iter().fold(1u64, |n, &d| n.saturating_mul(d as u64));
        let free = budget.saturating_sub(count(w).saturating_mul(32));
        let cost = count(&x[1..])
            .saturating_mul(24)
            .saturating_add(count(&y[1..]).saturating_mul(40));
        let rows = (free / cost.max(1)).clamp(1, x[0] as u64);
        let rows = if rows < x[0] as u64 && rows >= 32 {
            rows / 32 * 32
        } else {
            rows
        };
        #[cfg(feature = "gpu")]
        let rows = if let Some(g) = gpu.and_then(|s| s.active()) {
            g.adjust_rows(
                [x[0] as u64, count(&x[1..]), count(&y[1..]), count(w)],
                rows,
                budget,
            )
        } else {
            rows
        };
        return Ok(Value::Int(rows as i64));
    }
    #[cfg(feature = "gpu")]
    if let Some(session) = gpu {
        if let Some(result) = resident_update(session, name, &args, store)? {
            return Ok(result);
        }
        session.flush()?;
    }
    match name {
        "sgd" => sgd(args, store),
        "accumulate" => {
            let sum = fetch_operand(&args, 0, store)?;
            let grad = fetch_operand(&args, 1, store)?;
            let result = add(&sum, &mul(&grad, &scalar(required_scalar(&args, 2)?))?)?;
            store_insert(store, result.shape, result.dtype, result.data)
        }
        "momentum_velocity" => momentum_velocity(args, store),
        "momentum" => momentum(args, store),
        "adam_moment1" => adam_moment1(args, store),
        "adam_moment2" => adam_moment2(args, store),
        "adam" => adam(args, store),
        "adamw" => adamw(args, store),
        _ => unreachable!("name was already matched against ARGUMENT_COUNTS above"),
    }
}

#[cfg(feature = "gpu")]
fn resident_update(
    session: &crate::gpu::Session,
    name: &str,
    args: &[Value],
    store: &RefCell<TensorStore>,
) -> Result<Option<Value>, RuntimeError> {
    use reasonscript_tensor_gpu::{Op, Update};
    let count = match name {
        "adam" | "adamw" => 4,
        "momentum" => 3,
        _ => 2,
    };
    let tensors = store.borrow();
    let mut inputs = Vec::new();
    for arg in &args[..count] {
        let Value::Tensor(id) = arg else {
            return Ok(None);
        };
        let t = tensors.entry(id).map_err(core_err)?;
        if t.dtype != Dtype::F32 && !(t.dtype == Dtype::F64 && t.resident()) {
            return Ok(None);
        }
        inputs.push(t);
    }
    let shape = inputs[0].shape.clone();
    if inputs.iter().any(|v| v.shape != shape) {
        return Ok(None);
    }
    let rate = |i| required_scalar(args, i);
    let op = match name {
        "sgd" => Op::Sgd(rate(2)? as f32),
        // The velocity kernel already implements a + factor * b.
        "accumulate" => Op::Update(Update::Velocity(rate(2)? as f32)),
        "momentum_velocity" => Op::Update(Update::Velocity(rate(2)? as f32)),
        "momentum" => Op::Update(Update::Momentum {
            lr: rate(3)? as f32,
            beta: rate(4)? as f32,
        }),
        "adam_moment1" => Op::Update(Update::Moment1(rate(2)?)),
        "adam_moment2" => Op::Update(Update::Moment2(rate(2)?)),
        "adam" | "adamw" => {
            let step = required_step(args, 4)? as f64;
            let (b1, b2) = (rate(6)?, rate(7)?);
            Op::Update(Update::Adam {
                lr: rate(5)? as f32,
                beta1: b1,
                beta2: b2,
                correction1: (1. - b1.powf(step)) as f32,
                correction2: (1. - b2.powf(step)) as f32,
                epsilon: rate(8)? as f32,
                decay: if name == "adamw" { rate(9)? as f32 } else { 0. },
            })
        }
        _ => return Ok(None),
    };
    if let Op::Sgd(rate) = op {
        if !rate.is_finite() {
            return Ok(None);
        }
    }
    let n = shape.iter().product::<usize>();
    let bytes = (1 + inputs.iter().filter(|t| !t.resident()).count()) as u64 * 4 * n as u64;
    let err = |e| RuntimeError::new("RT-GPU-002", e);
    let Some(device) = session
        .select(op, n, inputs.iter().any(|t| t.resident()), bytes)
        .map_err(err)?
    else {
        return Ok(None);
    };
    let values = inputs
        .iter()
        .map(|t| t.upload(device).map_err(core_err))
        .collect::<Result<Vec<_>, _>>()?;
    let (out, cmd) = device.prepare_update(op, &values).map_err(err)?;
    drop(tensors);
    session.update(cmd)?;
    // All optimizers promote scalar hyperparameters to f64. Keep native
    // f32 storage for the next resident update or an explicit cast.
    let id = store
        .borrow_mut()
        .insert_buffer(shape, Dtype::F64, out, None)
        .map_err(core_err)?;
    Ok(Some(Value::Tensor(std::rc::Rc::from(id))))
}

fn scalar(value: f64) -> TensorData {
    TensorData {
        shape: Vec::new(),
        dtype: Dtype::F64,
        data: vec![value],
    }
}

fn elementwise(
    left: &TensorData,
    right: &TensorData,
    op: impl Fn(f64, f64) -> f64,
) -> Result<TensorData, RuntimeError> {
    let (shape, dtype, data) = ops::broadcast_binary(left, right, op, None).map_err(core_err)?;
    Ok(TensorData { shape, dtype, data })
}

fn fetch_operand(
    args: &[Value],
    index: usize,
    store: &RefCell<TensorStore>,
) -> Result<TensorData, RuntimeError> {
    let id = operand_id(args, index, store)?;
    fetch(store, &id)
}

fn required_scalar(args: &[Value], index: usize) -> Result<f64, RuntimeError> {
    let value = arg(args, index)
        .ok_or_else(|| RuntimeError::new("OPT-002", "missing Optimizer scalar argument"))?;
    as_f64(value)
}

fn required_step(args: &[Value], index: usize) -> Result<i64, RuntimeError> {
    match arg(args, index) {
        Some(Value::Int(value)) if *value >= 1 => Ok(*value),
        Some(_) => Err(RuntimeError::new(
            "OPT-005",
            "Optimizer step count must be a positive Int",
        )),
        None => Err(RuntimeError::new(
            "OPT-002",
            "missing Optimizer step argument",
        )),
    }
}

fn sub(a: &TensorData, b: &TensorData) -> Result<TensorData, RuntimeError> {
    elementwise(a, b, |x, y| x - y)
}

fn mul(a: &TensorData, b: &TensorData) -> Result<TensorData, RuntimeError> {
    elementwise(a, b, |x, y| x * y)
}

fn add(a: &TensorData, b: &TensorData) -> Result<TensorData, RuntimeError> {
    elementwise(a, b, |x, y| x + y)
}

fn div(a: &TensorData, b: &TensorData) -> Result<TensorData, RuntimeError> {
    elementwise(a, b, |x, y| x / y)
}

fn sqrt(a: &TensorData) -> TensorData {
    TensorData {
        shape: a.shape.clone(),
        dtype: a.dtype,
        data: a.data.iter().map(|value| value.sqrt()).collect(),
    }
}

// param, grad, lr
fn sgd(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let param = fetch_operand(&args, 0, store)?;
    let grad = fetch_operand(&args, 1, store)?;
    let lr = required_scalar(&args, 2)?;
    let result = sub(&param, &mul(&grad, &scalar(lr))?)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

// grad, velocity, momentum
fn momentum_velocity(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let result = momentum_velocity_data(&args, store)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

fn momentum_velocity_data(
    args: &[Value],
    store: &RefCell<TensorStore>,
) -> Result<TensorData, RuntimeError> {
    let grad = fetch_operand(args, 0, store)?;
    let velocity = fetch_operand(args, 1, store)?;
    let momentum = required_scalar(args, 2)?;
    add(&mul(&scalar(momentum), &velocity)?, &grad)
}

// param, grad, velocity, lr, momentum
fn momentum(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let param = fetch_operand(&args, 0, store)?;
    let velocity_args = [args[1].clone(), args[2].clone(), args[4].clone()];
    let new_velocity = momentum_velocity_data(&velocity_args, store)?;
    let lr = required_scalar(&args, 3)?;
    let result = sub(&param, &mul(&scalar(lr), &new_velocity)?)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

// grad, m, beta1
fn adam_moment1(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let result = adam_moment1_data(&args, store)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

fn adam_moment1_data(
    args: &[Value],
    store: &RefCell<TensorStore>,
) -> Result<TensorData, RuntimeError> {
    let grad = fetch_operand(args, 0, store)?;
    let m = fetch_operand(args, 1, store)?;
    let beta1 = required_scalar(args, 2)?;
    add(
        &mul(&scalar(beta1), &m)?,
        &mul(&scalar(1.0 - beta1), &grad)?,
    )
}

// grad, v, beta2
fn adam_moment2(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let result = adam_moment2_data(&args, store)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

fn adam_moment2_data(
    args: &[Value],
    store: &RefCell<TensorStore>,
) -> Result<TensorData, RuntimeError> {
    let grad = fetch_operand(args, 0, store)?;
    let v = fetch_operand(args, 1, store)?;
    let beta2 = required_scalar(args, 2)?;
    let grad_sq = mul(&grad, &grad)?;
    add(
        &mul(&scalar(beta2), &v)?,
        &mul(&scalar(1.0 - beta2), &grad_sq)?,
    )
}

/// Returns `(update, scaled_update)` where `update = m_hat / (sqrt(v_hat) + eps)`
/// and `scaled_update = lr * update` -- shared by `adam` and `adamw`.
fn adam_update(
    args: &[Value],
    store: &RefCell<TensorStore>,
) -> Result<(TensorData, TensorData), RuntimeError> {
    let step = required_step(args, 4)?;
    let lr = required_scalar(args, 5)?;
    let beta1 = required_scalar(args, 6)?;
    let beta2 = required_scalar(args, 7)?;
    let eps = required_scalar(args, 8)?;

    let moment1_args = [args[1].clone(), args[2].clone(), args[6].clone()];
    let moment2_args = [args[1].clone(), args[3].clone(), args[7].clone()];
    let new_m = adam_moment1_data(&moment1_args, store)?;
    let new_v = adam_moment2_data(&moment2_args, store)?;

    let bias_correction1 = 1.0 - beta1.powf(step as f64);
    let bias_correction2 = 1.0 - beta2.powf(step as f64);
    let m_hat = div(&new_m, &scalar(bias_correction1))?;
    let v_hat = div(&new_v, &scalar(bias_correction2))?;
    let update = div(&m_hat, &add(&sqrt(&v_hat), &scalar(eps))?)?;
    let scaled = mul(&scalar(lr), &update)?;
    Ok((update, scaled))
}

// param, grad, m, v, step, lr, beta1, beta2, eps
fn adam(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let param = fetch_operand(&args, 0, store)?;
    let (_update, scaled) = adam_update(&args, store)?;
    let result = sub(&param, &scaled)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

// param, grad, m, v, step, lr, beta1, beta2, eps, weight_decay
fn adamw(args: Vec<Value>, store: &RefCell<TensorStore>) -> VResult {
    let param = fetch_operand(&args, 0, store)?;
    let (_update, scaled) = adam_update(&args, store)?;
    let lr = required_scalar(&args, 5)?;
    let weight_decay = required_scalar(&args, 9)?;
    let decay = mul(&scalar(lr), &mul(&scalar(weight_decay), &param)?)?;
    let result = sub(&sub(&param, &scaled)?, &decay)?;
    store_insert(store, result.shape, result.dtype, result.data)
}

// One full-batch linear MSE update per step. Columns are independent,
// so each GPU workgroup can run the entire recurrence without a host fence.
fn train_mse_sgd(
    args: &[Value],
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] gpu: Option<&crate::gpu::Session>,
) -> VResult {
    let steps = required_step(args, 3)? as usize;
    let lr = required_scalar(args, 4)? as f32;
    #[cfg(feature = "gpu")]
    if let Some(session) = gpu {
        session.flush()?;
    }
    let tensors = store.borrow();
    let input = |i: usize| {
        let Value::Tensor(id) = &args[i] else {
            return Err(RuntimeError::new("OPT-003", "expected Tensor"));
        };
        tensors.entry(id).map_err(core_err)
    };
    let (x, y, w) = (input(0)?, input(1)?, input(2)?);
    if [x, y, w]
        .iter()
        .any(|t| t.dtype != Dtype::F32 || t.shape.len() != 2 || t.shape.contains(&0))
        || x.shape[0] != y.shape[0]
        || x.shape[1] != w.shape[0]
        || w.shape[1] != y.shape[1]
    {
        return Err(RuntimeError::new(
            "OPT-003",
            "expected f32 matrices X[M,K], Y[M,N], W[K,N]",
        ));
    }
    let (m, k, n) = (x.shape[0], x.shape[1], y.shape[1]);
    if m > 65535
        || k > 256
        || n > 65535
        || steps > 65535
        || (m as u64) * k as u64 * n as u64 * steps as u64 > 1 << 30
        || !lr.is_finite()
    {
        return Err(RuntimeError::new(
            "OPT-003",
            "training loop exceeds limits or invalid learning rate",
        ));
    }
    #[cfg(feature = "gpu")]
    if let Some(session) = gpu {
        let err = |e| RuntimeError::new("RT-GPU-002", e);
        if let Some(device) = session
            .select(
                reasonscript_tensor_gpu::Op::Matmul { m, k, n },
                m * n,
                [x, y, w].iter().any(|t| t.resident()),
                4 * (m * k + m * n + 2 * k * n) as u64,
            )
            .map_err(err)?
        {
            let values = [
                x.upload(device).map_err(core_err)?,
                y.upload(device).map_err(core_err)?,
                w.upload(device).map_err(core_err)?,
            ];
            let out = device
                .train_mse_sgd(values, [m, k, n], steps, lr)
                .map_err(err)?;
            drop(tensors);
            let id = store
                .borrow_mut()
                .insert_buffer(vec![k, n], Dtype::F32, out, None)
                .map_err(core_err)?;
            return Ok(Value::Tensor(std::rc::Rc::from(id)));
        }
    }
    drop(tensors);
    let (x, y, w) = (
        fetch_operand(args, 0, store)?,
        fetch_operand(args, 1, store)?,
        fetch_operand(args, 2, store)?,
    );
    let mut weights: Vec<_> = w.data.iter().map(|&v| v as f32).collect();
    let mut grad = vec![0f32; k * n];
    for _ in 0..steps {
        grad.fill(0.);
        for r in 0..m {
            for c in 0..n {
                let pred = (0..k)
                    .map(|j| x.data[r * k + j] as f32 * weights[j * n + c])
                    .sum::<f32>();
                let error = pred - y.data[r * n + c] as f32;
                for j in 0..k {
                    grad[j * n + c] += error * x.data[r * k + j] as f32;
                }
            }
        }
        for (v, g) in weights.iter_mut().zip(&grad) {
            *v -= lr * (g * (2. / (m * n) as f32));
            if !v.is_finite() {
                return Err(RuntimeError::new("OPT-004", "non-finite training result"));
            }
        }
    }
    store_insert(
        store,
        vec![k, n],
        Dtype::F32,
        weights.into_iter().map(f64::from).collect(),
    )
}

fn train_conv_adamw(
    args: &[Value],
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] gpu: Option<&crate::gpu::Session>,
) -> VResult {
    let steps = required_step(args, 3)? as usize;
    let mut hyper = [0.; 5];
    for (i, v) in hyper.iter_mut().enumerate() {
        *v = required_scalar(args, i + 4)?;
    }
    let [lr, b1, b2, eps, decay] = hyper;
    if steps > 256
        || hyper.iter().any(|&v| !(v as f32).is_finite())
        || !(0.0..1.).contains(&b1)
        || !(0.0..1.).contains(&b2)
        || eps as f32 <= 0.
    {
        return Err(RuntimeError::new(
            "OPT-003",
            "invalid AdamW hyperparameters or step limit",
        ));
    }
    #[cfg(feature = "gpu")]
    if let Some(s) = gpu {
        s.flush()?;
    }
    let tensors = store.borrow();
    let get = |i: usize| {
        let Value::Tensor(id) = &args[i] else {
            return Err(RuntimeError::new("OPT-003", "expected Tensor"));
        };
        tensors.entry(id).map_err(core_err)
    };
    let (x, y, w) = (get(0)?, get(1)?, get(2)?);
    if [x, y, w]
        .iter()
        .any(|v| v.shape.len() != 4 || v.dtype != Dtype::F32 || v.shape.contains(&0))
        || x.shape[0] != y.shape[0]
        || x.shape[2..] != y.shape[2..]
        || w.shape[0] != y.shape[1]
        || w.shape[1] != x.shape[1]
        || w.shape[2] != w.shape[3]
        || !matches!(w.shape[2], 1 | 3)
    {
        return Err(RuntimeError::new(
            "OPT-003",
            "expected f32 NCHW samples and targets and OIHW 1x1 or 3x3 weights",
        ));
    }
    let size = w.shape[2];
    let len = y.shape.iter().product::<usize>();
    if len as u128 * x.shape[1] as u128 * (size * size * steps) as u128 > 1u128 << 32 {
        return Err(RuntimeError::new(
            "OPT-003",
            "convolution training graph exceeds work limit",
        ));
    }
    #[cfg(feature = "gpu")]
    if let Some(session) = gpu {
        use reasonscript_tensor_gpu::{Op, Window};
        let window = Window {
            input: x.shape.as_slice().try_into().unwrap(),
            output: y.shape.as_slice().try_into().unwrap(),
            kernel: [size; 2],
            stride: [1; 2],
            padding: [size / 2; 2],
            dilation: [1; 2],
        };
        let err = |e| RuntimeError::new("RT-GPU-002", e);
        let bytes = 4
            * (x.shape.iter().product::<usize>() + 3 * len + 5 * w.shape.iter().product::<usize>())
                as u64;
        if let Some(device) = session
            .select(
                Op::Conv2d { window, groups: 1 },
                len,
                [x, y, w].iter().any(|t| t.resident()),
                bytes,
            )
            .map_err(err)?
        {
            let out = device
                .train_conv_adamw(
                    [
                        x.upload(device).map_err(core_err)?,
                        y.upload(device).map_err(core_err)?,
                        w.upload(device).map_err(core_err)?,
                    ],
                    window,
                    steps,
                    hyper,
                )
                .map_err(err)?;
            let shape = w.shape.clone();
            drop(tensors);
            let id = store
                .borrow_mut()
                .insert_buffer(shape, Dtype::F32, out, None)
                .map_err(core_err)?;
            return Ok(Value::Tensor(std::rc::Rc::from(id)));
        }
    }
    drop(tensors);
    let (x, y, mut w) = (
        fetch_operand(args, 0, store)?,
        fetch_operand(args, 1, store)?,
        fetch_operand(args, 2, store)?,
    );
    let (ci, co, h, width) = (x.shape[1], w.shape[0], x.shape[2], x.shape[3]);
    let mut m = vec![0.; w.data.len()];
    let mut v = m.clone();
    let mut grad = m.clone();
    for step in 1..=steps {
        let (_, _, z) = ops::conv2d(&x, &w, None, &[1, 1], &[(size / 2) as i64; 2], &[1, 1], 1)
            .map_err(core_err)?;
        grad.fill(0.);
        for (i, &a) in z.iter().enumerate() {
            if a <= 0. {
                continue;
            }
            let delta = 2. * (a - y.data[i]) / len as f64;
            let plane = i / (h * width);
            for c in 0..ci {
                for r in 0..size {
                    let row = (i / width % h + r).wrapping_sub(size / 2);
                    if row >= h {
                        continue;
                    }
                    for s in 0..size {
                        let col = (i % width + s).wrapping_sub(size / 2);
                        if col < width {
                            grad[((plane % co * ci + c) * size + r) * size + s] +=
                                delta * x.data[((plane / co * ci + c) * h + row) * width + col];
                        }
                    }
                }
            }
        }
        let corr1 = 1. - b1.powi(step as i32);
        let corr2 = 1. - b2.powi(step as i32);
        for (i, t) in w.data.iter_mut().enumerate() {
            m[i] = b1 * m[i] + (1. - b1) * grad[i];
            v[i] = b2 * v[i] + (1. - b2) * grad[i] * grad[i];
            let delta = (m[i] / corr1) / ((v[i] / corr2).sqrt() + eps);
            *t = (*t - lr * delta - lr * (decay * *t)) as f32 as f64;
            if !t.is_finite() {
                return Err(RuntimeError::new("OPT-004", "non-finite training result"));
            }
        }
    }
    store_insert(store, w.shape, Dtype::F32, w.data)
}

fn batch_norm(
    args: &[Value],
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] session: Option<&crate::gpu::Session>,
) -> VResult {
    let invalid = || RuntimeError::new("OPT-003", "invalid batch normalization arguments");
    let [Value::Tensor(x), Value::Tensor(scale), Value::Tensor(shift), _] = args else {
        return Err(invalid());
    };
    let eps = required_scalar(args, 3)? as f32;
    let t = store.borrow();
    let input = t.entry(x).map_err(core_err)?;
    let gamma = t.entry(scale).map_err(core_err)?;
    let beta = t.entry(shift).map_err(core_err)?;
    let shape = input.shape.clone();
    if shape.len() < 2
        || shape.contains(&0)
        || !eps.is_finite()
        || eps <= 0.
        || [input, gamma, beta].iter().any(|v| v.dtype != Dtype::F32)
        || gamma.shape != [shape[1]]
        || beta.shape != gamma.shape
    {
        return Err(invalid());
    }
    let grad = reasonscript_tensor_core::GradOp::BatchNorm {
        input: x.to_string(),
        gamma: scale.to_string(),
        beta: shift.to_string(),
        epsilon: eps as f64,
    };
    #[cfg(feature = "gpu")]
    if let Some(s) = session {
        let n = shape.iter().product::<usize>();
        let op = reasonscript_tensor_gpu::Op::BatchNorm {
            channels: shape[1],
            spatial: shape[2..].iter().product(),
            epsilon: eps,
            gradient: 0,
        };
        let err = |e| RuntimeError::new("RT-GPU-002", e);
        if let Some(g) = s
            .select(op, n, input.resident(), (n * 2 + 2 * shape[1]) as u64 * 4)
            .map_err(err)?
        {
            let (out, cmd) = g
                .prepare_with_bias(
                    op,
                    input.upload(g).map_err(core_err)?,
                    gamma.upload(g).map_err(core_err)?,
                    Some(beta.upload(g).map_err(core_err)?),
                )
                .map_err(err)?;
            drop(t);
            let id = store
                .borrow_mut()
                .insert_device(shape, Dtype::F32, out, grad)
                .map_err(core_err)?;
            s.enqueue(cmd)?;
            return Ok(Value::Tensor(id.into()));
        }
        s.flush()?;
    }
    let (data, _, _) = reasonscript_tensor_core::autograd::batch_norm(
        t.get(x).map_err(core_err)?,
        t.get(scale).map_err(core_err)?,
        t.get(shift).map_err(core_err)?,
        eps as f64,
        None,
    );
    drop(t);
    let id = store
        .borrow_mut()
        .insert_with_grad(shape, Dtype::F32, data, grad)
        .map_err(core_err)?;
    Ok(Value::Tensor(id.into()))
}
