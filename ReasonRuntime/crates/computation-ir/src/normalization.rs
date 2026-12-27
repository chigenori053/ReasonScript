//! Explicit EMA state [2,C] is serializable independently of the gradient tape.
use super::*;

pub(super) fn run(
    name: &str,
    args: &[Value],
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] session: Option<&crate::gpu::Session>,
) -> VResult {
    let invalid = || RuntimeError::new("OPT-003", "invalid batch normalization arguments");
    let running = name == "running_stats";
    let fold = name == "fold_batch_norm";
    let scalar = required_scalar(args, args.len() - 1)? as f32;
    let x = operand_id(args, 0, store)?;
    let old = operand_id(args, 1, store)?;
    let (shape, c, spatial) = {
        let t = store.borrow();
        let input = t.entry(&x).map_err(core_err)?;
        let stats = t.entry(&old).map_err(core_err)?;
        if input.shape.len() < 2
            || input.shape.contains(&0)
            || (fold && input.shape.len() != 4)
            || input.dtype != Dtype::F32
            || !scalar.is_finite()
            || (if running {
                !(0.0..=1.).contains(&scalar)
            } else {
                scalar <= 0.
            })
        {
            return Err(invalid());
        }
        let c = input.shape[if fold { 0 } else { 1 }];
        if stats.dtype != Dtype::F32 || stats.shape != [2, c] {
            return Err(invalid());
        }
        (
            input.shape.clone(),
            c,
            input.shape[2..].iter().product::<usize>(),
        )
    };
    let output = if running { vec![2, c] } else { shape.clone() };
    let mut scale = vec![];
    let mut offset = vec![];
    if !running {
        #[cfg(feature = "gpu")]
        if let Some(s) = session {
            s.flush()?;
        }
        let stats = fetch_operand(args, 1, store)?;
        let channel = |i| {
            let a = fetch_operand(args, i, store)?;
            if a.shape != [c] || a.dtype != Dtype::F32 {
                return Err(invalid());
            }
            Ok(a.data)
        };
        let gamma = channel(2)?;
        let beta = channel(3)?;
        let bias = if fold { channel(4)? } else { vec![0.; c] };
        for i in 0..c {
            let variance = stats.data[c + i];
            if variance < 0. {
                return Err(invalid());
            }
            let k = gamma[i] / (variance + scalar as f64).sqrt();
            scale.push(k);
            offset.push(beta[i] + (bias[i] - stats.data[i]) * k);
        }
        if fold {
            let mut weights = fetch_operand(args, 0, store)?.data;
            let stride = weights.len() / c;
            for (i, v) in weights.iter_mut().enumerate() {
                *v *= scale[i / stride];
            }
            let w = store_insert(store, shape, Dtype::F32, weights)?;
            let b = store_insert(store, vec![c], Dtype::F32, offset)?;
            return Ok(Value::Array(std::rc::Rc::new(RefCell::new(vec![w, b]))));
        }
    }
    #[cfg(feature = "gpu")]
    if let Some(s) = session {
        let t = store.borrow();
        let input = t.entry(&x).map_err(core_err)?;
        let op = reasonscript_tensor_gpu::Op::BatchNorm {
            channels: c,
            spatial,
            epsilon: scalar,
            gradient: if running { 4 } else { 5 },
        };
        let err = |e| RuntimeError::new("RT-GPU-002", e);
        let n = shape.iter().product::<usize>();
        if let Some(g) = s
            .select(op, n, input.resident(), (2 * n + 4 * c) as u64 * 4)
            .map_err(err)?
        {
            let (a, b) = if running {
                let previous = t
                    .entry(&old)
                    .map_err(core_err)?
                    .upload(g)
                    .map_err(core_err)?;
                (previous.clone(), previous.clone())
            } else {
                (
                    g.upload(&scale).map_err(err)?,
                    g.upload(&offset).map_err(err)?,
                )
            };
            let (out, cmd) = g
                .prepare_with_bias(op, input.upload(g).map_err(core_err)?, &a, Some(&b))
                .map_err(err)?;
            drop(t);
            let id = store
                .borrow_mut()
                .insert_buffer(output, Dtype::F32, out, None)
                .map_err(core_err)?;
            s.enqueue(cmd)?;
            return Ok(Value::Tensor(id.into()));
        }
        s.flush()?;
    }
    let mut data = fetch_operand(args, 0, store)?.data;
    if running {
        let mut stats = vec![0.; 2 * c];
        let count = (data.len() / c) as f64;
        for (i, &v) in data.iter().enumerate() {
            stats[i / spatial % c] += v / count;
        }
        for (i, &v) in data.iter().enumerate() {
            let j = i / spatial % c;
            stats[c + j] += (v - stats[j]).powi(2) / count;
        }
        for (v, prev) in stats.iter_mut().zip(fetch_operand(args, 1, store)?.data) {
            *v = *v * (1. - scalar as f64) + prev * scalar as f64;
        }
        data = stats;
    } else {
        for (i, v) in data.iter_mut().enumerate() {
            let j = i / spatial % c;
            *v = *v * scale[j] + offset[j];
        }
    }
    store_insert(store, output, Dtype::F32, data)
}
