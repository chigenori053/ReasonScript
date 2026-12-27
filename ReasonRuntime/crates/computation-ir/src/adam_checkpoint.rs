// One ordinary checksummed .rstensor contains the complete optimizer
// boundary. f64 preserves both CPU states and widened device f32 values.
use super::*;
use std::rc::Rc;
const MAGIC: f64 = 140401.;
fn invalid() -> RuntimeError {
    RuntimeError::new("OPT-006", "invalid AdamW checkpoint or state triples")
}

pub(super) fn run(
    name: &str,
    args: &[Value],
    store: &RefCell<TensorStore>,
    #[cfg(feature = "gpu")] session: Option<&crate::gpu::Session>,
) -> VResult {
    #[cfg(feature = "gpu")]
    if let Some(s) = session {
        s.flush()?;
    }
    #[cfg(feature = "gpu")]
    let device = session.and_then(|s| s.active());
    if matches!(name, "training_resume" | "training_keep") {
        #[cfg(feature = "gpu")]
        if let Some(g) = device {
            if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--serve"))
                && !g.profiling()
            {
                return live::run(name, args, store, g);
            }
        }
        return Err(RuntimeError::new(
            "OPT-007",
            "training state requires a resident GPU without profiling",
        ));
    }
    let full = matches!(name, "training_checkpoint" | "training_restore");
    if name == "adamw_checkpoint" || name == "training_checkpoint" {
        let Value::Array(states) = &args[0] else {
            return Err(invalid());
        };
        let states = states.borrow();
        let step = required_step(args, 1)?;
        if states.is_empty() || states.len() % 3 != 0 || step > i32::MAX as i64 {
            return Err(invalid());
        }
        let (scale, stable) = (1., 0.);
        #[cfg(feature = "gpu")]
        let (scale, stable) = device.map_or((scale, stable), |g| {
            (g.loss_scale.get() as f64, g.stable.get() as f64)
        });
        let mut data = vec![
            MAGIC,
            if full { 2. } else { 1. },
            step as f64,
            scale,
            stable,
            (states.len() / 3) as f64,
        ];
        if full {
            let loader = Loader::read(args, store)?;
            data.extend(loader.fields);
            data.push(loader.order.len() as f64);
            data.extend(loader.order);
        }
        let tensors = store.borrow();
        #[cfg(feature = "gpu")]
        if device.is_some() {
            reasonscript_tensor_core::store::StoredTensor::prefetch_host(states.iter().filter_map(
                |v| match v {
                    Value::Tensor(id) => tensors.entry(id).ok(),
                    _ => None,
                },
            ))
            .map_err(core_err)?;
        }
        for group in states.chunks_exact(3) {
            let mut shape = None;
            for (j, value) in group.iter().enumerate() {
                let Value::Tensor(id) = value else {
                    return Err(invalid());
                };
                let t = tensors.get(id).map_err(core_err)?;
                if j == 0 {
                    if t.shape.len() > 32 || t.data.is_empty() {
                        return Err(invalid());
                    }
                    shape = Some(&t.shape);
                    data.push(t.shape.len() as f64);
                    data.extend(t.shape.iter().map(|&v| v as f64));
                }
                if Some(&t.shape) != shape || (j == 2 && t.data.iter().any(|v| *v < 0.)) {
                    return Err(invalid());
                }
                data.push(match t.dtype {
                    Dtype::F32 => 32.,
                    Dtype::F64 => 64.,
                    _ => return Err(invalid()),
                });
                tensors
                    .check_output_shape(&[data.len() + t.data.len()], Dtype::F64)
                    .map_err(core_err)?;
                data.extend_from_slice(&t.data);
            }
        }
        drop(tensors);
        return store_insert(store, vec![data.len()], Dtype::F64, data);
    }

    let packet = fetch_operand(args, 0, store)?;
    if packet.dtype != Dtype::F64 || packet.shape.len() != 1 {
        return Err(invalid());
    }
    let mut input = packet.data.as_slice();
    fn integer(input: &mut &[f64]) -> Result<usize, RuntimeError> {
        let (&v, rest) = input.split_first().ok_or_else(invalid)?;
        *input = rest;
        if v < 0. || v > i32::MAX as f64 || v.fract() != 0. {
            return Err(invalid());
        }
        Ok(v as usize)
    }
    if integer(&mut input)? != MAGIC as usize || integer(&mut input)? != if full { 2 } else { 1 } {
        return Err(invalid());
    }
    let step = integer(&mut input)?;
    let (&scale, rest) = input.split_first().ok_or_else(invalid)?;
    input = rest;
    let stable = integer(&mut input)?;
    let count = integer(&mut input)?;
    if step == 0
        || !(0.00390625..=32768.).contains(&scale)
        || scale.log2().fract() != 0.
        || stable >= 32
        || count == 0
        || count > input.len() / 7
    {
        return Err(invalid());
    }
    let loader = if full {
        let fields = input.get(..5).ok_or_else(invalid)?.try_into().unwrap();
        input = &input[5..];
        let size = integer(&mut input)?;
        let order = input.get(..size).ok_or_else(invalid)?.to_vec();
        input = &input[size..];
        Some(Loader::checked(fields, order)?)
    } else {
        None
    };
    let mut records = Vec::new();
    for _ in 0..count {
        let rank = integer(&mut input)?;
        if rank > 32 {
            return Err(invalid());
        }
        let shape = (0..rank)
            .map(|_| integer(&mut input))
            .collect::<Result<Vec<_>, _>>()?;
        let len = shape
            .iter()
            .try_fold(1usize, |a, &b| a.checked_mul(b))
            .filter(|&v| v > 0)
            .ok_or_else(invalid)?;
        for j in 0..3 {
            let dtype = match integer(&mut input)? {
                32 => Dtype::F32,
                64 => Dtype::F64,
                _ => return Err(invalid()),
            };
            let data = input.get(..len).ok_or_else(invalid)?;
            if data.iter().any(|&v| {
                !v.is_finite()
                    || (j == 2 && v < 0.)
                    || (dtype == Dtype::F32 && !(v as f32).is_finite())
            }) {
                return Err(invalid());
            }
            input = &input[len..];
            store
                .borrow()
                .check_output_shape(&shape, dtype)
                .map_err(core_err)?;
            records.push((shape.clone(), dtype, data));
        }
    }
    if !input.is_empty() {
        return Err(invalid());
    }
    let mut result = vec![store_insert(store, vec![], Dtype::I32, vec![step as f64])?];
    if let Some(loader) = loader {
        loader.append(store, &mut result)?;
    }
    for (shape, dtype, data) in records {
        #[cfg(feature = "gpu")]
        if let Some(g) = device {
            let buffer = g
                .upload(data)
                .map_err(|e| RuntimeError::new("RT-GPU-002", e))?;
            let id = store
                .borrow_mut()
                .insert_buffer(shape, dtype, buffer, None)
                .map_err(core_err)?;
            result.push(Value::Tensor(Rc::from(id)));
            continue;
        }
        result.push(store_insert(store, shape, dtype, data.to_vec())?);
    }
    #[cfg(feature = "gpu")]
    if let Some(g) = device {
        g.restore_scale(scale as f32, stable as u32);
    }
    Ok(Value::Array(Rc::new(RefCell::new(result))))
}

// Random operators use an explicit seed and stream. Save the next stream
// alongside the actual permutation, including a partially consumed epoch.
struct Loader {
    fields: [f64; 5],
    order: Vec<f64>,
}
impl Loader {
    fn checked(fields: [f64; 5], order: Vec<f64>) -> Result<Self, RuntimeError> {
        let [epoch, cursor, batch, _, _] = fields;
        if fields
            .iter()
            .any(|x| x.fract() != 0. || x.abs() > 9007199254740991.)
            || epoch < 0.
            || cursor < 0.
            || cursor > order.len() as f64
            || batch < 1.
            || batch > order.len() as f64
        {
            return Err(invalid());
        }
        let mut seen = vec![false; order.len()];
        for &i in &order {
            if i.fract() != 0.
                || i < 0.
                || i >= order.len() as f64
                || std::mem::replace(&mut seen[i as usize], true)
            {
                return Err(invalid());
            }
        }
        Ok(Self { fields, order })
    }
    fn read(args: &[Value], store: &RefCell<TensorStore>) -> Result<Self, RuntimeError> {
        let Value::Array(meta) = &args[2] else {
            return Err(invalid());
        };
        let meta = meta.borrow();
        if meta.len() != 5 {
            return Err(invalid());
        }
        let mut fields = [0.; 5];
        for (field, v) in fields.iter_mut().zip(meta.iter()) {
            let Value::Int(n) = v else {
                return Err(invalid());
            };
            *field = *n as f64;
        }
        let order = fetch_operand(args, 3, store)?;
        if order.shape.len() != 1 || !matches!(order.dtype, Dtype::I64 | Dtype::I32) {
            return Err(invalid());
        }
        Self::checked(fields, order.data.to_vec())
    }
    fn append(
        &self,
        store: &RefCell<TensorStore>,
        result: &mut Vec<Value>,
    ) -> Result<(), RuntimeError> {
        for &v in &self.fields {
            result.push(store_insert(store, vec![], Dtype::I64, vec![v])?);
        }
        result.push(store_insert(
            store,
            vec![self.order.len()],
            Dtype::I64,
            self.order.clone(),
        )?);
        Ok(())
    }
}

#[cfg(feature = "gpu")]
pub use live::{finish_request, release_worker};
#[cfg(feature = "gpu")]
mod live {
    use super::*;
    use reasonscript_tensor_gpu::{DeviceTensor, Gpu};
    struct State {
        step: i64,
        loader: Loader,
        scale: f32,
        stable: u32,
        tensors: Vec<(Vec<usize>, Dtype, DeviceTensor)>,
    }
    thread_local! {
        static CURRENT: RefCell<Option<State>>=const {RefCell::new(None)};
        static STAGED: RefCell<Option<State>>=const {RefCell::new(None)};
    }
    pub fn release_worker() {
        drop(STAGED.with(RefCell::take));
        drop(CURRENT.with(RefCell::take));
        Gpu::release_worker_device();
    }

    // A later diagnostic in the request must leave the previous state usable.
    pub fn finish_request(success: bool) {
        if let Some(next) = STAGED.with(RefCell::take) {
            if success {
                CURRENT.with(|c| c.replace(Some(next)));
            }
        }
    }
    pub(super) fn run(
        name: &str,
        args: &[Value],
        store: &RefCell<TensorStore>,
        g: &Rc<Gpu>,
    ) -> VResult {
        if name == "training_resume" {
            return CURRENT.with(|cell| {
                let state = cell.borrow();
                let step = state.as_ref().map_or(0, |s| s.step);
                let mut out = vec![store_insert(store, vec![], Dtype::I32, vec![step as f64])?];
                if let Some(state) = state.as_ref() {
                    state.loader.append(store, &mut out)?;
                    for (shape, dtype, t) in &state.tensors {
                        let id = store
                            .borrow_mut()
                            .insert_buffer(shape.clone(), *dtype, t.clone(), None)
                            .map_err(core_err)?;
                        out.push(Value::Tensor(Rc::from(id)));
                    }
                    g.restore_scale(state.scale, state.stable);
                }
                Ok(Value::Array(Rc::new(RefCell::new(out))))
            });
        }
        let step = required_step(args, 1)?;
        let loader = Loader::read(args, store)?;
        let Value::Array(values) = &args[0] else {
            return Err(invalid());
        };
        let values = values.borrow();
        if step > i32::MAX as i64 || values.is_empty() || values.len() % 3 != 0 {
            return Err(invalid());
        }
        let store = store.borrow();
        let mut tensors = Vec::new();
        for group in values.chunks_exact(3) {
            let mut shape = None;
            for value in group {
                let Value::Tensor(id) = value else {
                    return Err(invalid());
                };
                let t = store.entry(id).map_err(core_err)?;
                if !matches!(t.dtype, Dtype::F32 | Dtype::F64)
                    || shape.is_some_and(|s| s != &t.shape)
                    || t.shape.contains(&0)
                {
                    return Err(invalid());
                }
                shape = Some(&t.shape);
                let buffer = t.upload(g).map_err(core_err)?;
                tensors.push((t.shape.clone(), t.dtype, buffer.clone()));
            }
        }
        STAGED.with(|s| {
            s.replace(Some(State {
                step,
                loader,
                scale: g.loss_scale.get(),
                stable: g.stable.get(),
                tensors,
            }))
        });
        Ok(Value::Int(step))
    }
}
