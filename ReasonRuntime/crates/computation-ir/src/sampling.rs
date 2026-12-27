//! Explicit 32-bit counter streams for the training loader. Keep the
//! language's existing tensor.random_* sequence unchanged.
use super::*;
fn invalid() -> RuntimeError {
    RuntimeError::new("RNG-001", "invalid training sampler arguments")
}
fn mix(mut v: u32) -> u32 {
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846ca68b);
    v ^ (v >> 16)
}
fn unit(key: u32, i: usize) -> f32 {
    (mix(key.wrapping_add(i as u32)) >> 8) as f32 / 16777216.
}
fn shuffle(key: u32, n: u32, mut x: u32) -> u32 {
    for r in 0..24 {
        let k = mix(key.wrapping_add(r));
        let y = (k % n + n - x) % n;
        if mix(k ^ x.min(y) ^ 0x85ebca6b) & 1 != 0 {
            x = y;
        }
    }
    x
}
pub(super) fn run(
    name: &str,
    args: &[Value],
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] session: Option<&crate::gpu::Session>,
) -> VResult {
    let uint = |idx: usize| match args[idx] {
        Value::Int(n) => u32::try_from(n).map_err(|_| invalid()),
        _ => Err(invalid()),
    };
    let (seed, stream) = (uint(1)?, uint(2)?);
    let mode = match name {
        "training_shuffle" => 0,
        "training_uniform" => 1,
        "training_dropout" => 3,
        "training_image" => 4,
        _ => 2,
    };
    let dtype = if mode == 0 { Dtype::I32 } else { Dtype::F32 };
    let (shape, width, image, flip, noise, input) = if mode == 3 {
        let Value::Tensor(id) = &args[0] else {
            return Err(invalid());
        };
        let tensors = store.borrow();
        let x = tensors.entry(id).map_err(core_err)?;
        let p = required_scalar(args, 3)? as f32;
        if x.dtype != Dtype::F32 || !(0.0..1.0).contains(&p) {
            return Err(invalid());
        }
        (x.shape.clone(), 1, 1, p, 0., None)
    } else if matches!(mode, 2 | 4) {
        let Value::Tensor(id) = &args[0] else {
            return Err(invalid());
        };
        let tensors = store.borrow();
        let x = tensors.entry(id).map_err(core_err)?;
        let [_, c, h, w] = x.shape.as_slice() else {
            return Err(invalid());
        };
        let flip = required_scalar(args, 3)?;
        let noise = if mode == 2 {
            required_scalar(args, 4)?
        } else {
            0.
        };
        if x.dtype != Dtype::F32
            || x.shape.contains(&0)
            || !(0.0..=1.).contains(&flip)
            || !(0.0..=f32::MAX as f64).contains(&noise)
        {
            return Err(invalid());
        }
        (
            x.shape.clone(),
            *w,
            c * h * w,
            flip as f32,
            noise as f32,
            Some(id),
        )
    } else {
        (vec![uint(0)? as usize], 1, 1, 0., 0., None)
    };
    let (height, pad, mean, stddev) = if mode == 4 {
        let pad = uint(4)?;
        let mean = required_scalar(args, 5)? as f32;
        let sd = required_scalar(args, 6)? as f32;
        if pad as usize > width.min(shape[2]) || !mean.is_finite() || !sd.is_finite() || sd <= 0. {
            return Err(invalid());
        }
        (shape[2], pad, mean, sd)
    } else {
        (1, 0, 0., 1.)
    };
    let count: usize = shape.iter().product();
    if !(1..=1 << 24).contains(&count) {
        return Err(invalid());
    }
    store
        .borrow()
        .check_output_shape(&shape, dtype)
        .map_err(core_err)?;
    #[cfg(feature = "gpu")]
    if let Some(s) = session {
        let op = reasonscript_tensor_gpu::Op::SampleData {
            count,
            mode,
            width,
            image,
            seed,
            stream,
            flip,
            noise,
            transform: [height as u32, pad, mean.to_bits(), stddev.to_bits()],
        };
        let err = |e| RuntimeError::new("RT-GPU-002", e);
        let resident = input.is_some_and(|id| store.borrow().entry(id).is_ok_and(|x| x.resident()));
        if let Some(g) = s
            .select(
                op,
                count,
                resident,
                4 * (count
                    + if input.is_some() && !resident {
                        count
                    } else {
                        1
                    }) as u64,
            )
            .map_err(err)?
        {
            let src = if let Some(id) = input {
                store
                    .borrow()
                    .entry(id)
                    .map_err(core_err)?
                    .upload(g)
                    .map_err(core_err)?
                    .clone()
            } else {
                g.upload(&[0.]).map_err(err)?
            };
            let (out, cmd) = g.prepare(op, &src, &src).map_err(err)?;
            let id = store
                .borrow_mut()
                .insert_buffer(shape, dtype, out, None)
                .map_err(core_err)?;
            s.enqueue(cmd)?;
            return Ok(Value::Tensor(std::rc::Rc::from(id)));
        }
        s.flush()?;
    }
    let key = mix(seed ^ mix(stream.wrapping_add(0x9e3779b9)));
    let data = {
        let tensors = store.borrow();
        let src = input
            .map(|id| tensors.get(id))
            .transpose()
            .map_err(core_err)?;
        (0..count)
            .map(|i| match mode {
                0 => shuffle(key, count as u32, i as u32) as f64,
                1 => unit(key, i) as f64,
                3 => {
                    if unit(key, i) < flip {
                        0.
                    } else {
                        (1f32 / (1. - flip)) as f64
                    }
                }
                _ => {
                    let j = if unit(key ^ 0x27d4eb2d, i / image) < flip {
                        i / width * width + width - 1 - i % width
                    } else {
                        i
                    };
                    if mode == 4 {
                        let shift = |salt: u32| {
                            (mix((key ^ salt).wrapping_add((i / image) as u32)) % (2 * pad + 1))
                                as usize
                        };
                        let x = (j % width + shift(0x5bd1e995)).wrapping_sub(pad as usize);
                        let y = (j / width % height + shift(0x85ebca6b)).wrapping_sub(pad as usize);
                        let area = width * height;
                        let val = if x < width && y < height {
                            src.unwrap().data[j / area * area + y * width + x] as f32
                        } else {
                            0.
                        };
                        return ((val - mean) / stddev) as f64;
                    }
                    (src.unwrap().data[j] as f32 + (2. * unit(key, i) - 1.) * noise) as f64
                }
            })
            .collect()
    };
    store_insert(store, shape, dtype, data)
}
