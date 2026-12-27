//! Record the reachable reverse graph before submitting anything. A CPU-only
//! node causes the entire pass to use the reference VJPs instead.
use super::*;
use crate::Dtype;
use reasonscript_tensor_gpu::{Command, DeviceTensor, Gpu, Op, Window, RESIDENT_LIMIT};
use std::rc::Rc;

struct Reverse<'a> {
    gpu: &'a Rc<Gpu>,
    store: &'a TensorStore,
    commands: Vec<Command>,
    gradients: HashMap<String, DeviceTensor>,
}

fn axes_params(shape: &[usize], axes: &[usize]) -> Option<([u32; 8], u32, usize)> {
    if shape.len() > 8 {
        return None;
    }
    let mut dims = [1; 8];
    for (dst, &dim) in dims.iter_mut().zip(shape) {
        *dst = dim as u32;
    }
    let mut mask = 0;
    let mut width = 1;
    for &i in axes {
        if mask & (1 << i) != 0 {
            return None;
        }
        mask |= 1 << i;
        width *= shape[i];
    }
    Some((dims, mask, width))
}

fn pair(values: &[i64]) -> [usize; 2] {
    [values[0] as usize, values[1] as usize]
}

impl Reverse<'_> {
    fn saved(&self, id: &str) -> Option<DeviceTensor> {
        self.store.entry(id).ok()?.device_buffer().cloned()
    }
    fn apply(&mut self, op: Op, a: &DeviceTensor, b: &DeviceTensor) -> Option<DeviceTensor> {
        let (out, cmd) = self.gpu.prepare_reverse(op, a, b, &self.commands).ok()?;
        self.commands.push(cmd);
        Some(out)
    }
    fn accumulate(&mut self, id: &str, mut grad: DeviceTensor) -> Option<()> {
        if let Some(prev) = self.gradients.remove(id) {
            grad = self.apply(Op::Add, &prev, &grad)?;
        }
        self.gradients.insert(id.into(), grad);
        Some(())
    }
    fn sum_axes(
        &mut self,
        dy: &DeviceTensor,
        shape: &[usize],
        axes: &[usize],
    ) -> Option<DeviceTensor> {
        let (dims, mask, width) = axes_params(shape, axes)?;
        if width == 1 {
            return Some(dy.clone());
        }
        self.apply(
            Op::Reduce {
                width,
                rank: shape.len(),
                mean: false,
                mask,
                dims,
            },
            dy,
            dy,
        )
    }
    fn unbroadcast(&mut self, id: &str, shape: &[usize], dy: &DeviceTensor) -> Option<()> {
        let target = &self.store.entry(id).ok()?.shape;
        let offset = shape.len().checked_sub(target.len())?;
        let axes: Vec<_> = (0..shape.len())
            .filter(|&i| i < offset || target[i - offset] == 1)
            .collect();
        let grad = self.sum_axes(dy, shape, &axes)?;
        self.accumulate(id, grad)
    }
    fn node(&mut self, id: &str, op: &GradOp, dy: &DeviceTensor) -> Option<()> {
        let store = self.store;
        let shape = |key: &str| store.entry(key).ok().map(|v| v.shape.as_slice());
        let tracked = |key: &str| store.autograd.is_tracked(key);
        let output = shape(id)?;
        self.saved(id)?;
        for key in op.input_ids() {
            let t = store.entry(key).ok()?;
            if !t.resident() || t.dtype != Dtype::F32 {
                return None;
            }
        }
        match op {
            GradOp::Broadcast2 { name, left, right } => {
                for (key, other, second) in [(left, right, false), (right, left, true)] {
                    if !tracked(key) {
                        continue;
                    }
                    let grad = match name.as_str() {
                        "add" => dy.clone(),
                        "subtract" if second => {
                            let zero = self.apply(Op::Subtract, dy, dy)?;
                            self.apply(Op::Subtract, &zero, dy)?
                        }
                        "subtract" => dy.clone(),
                        "multiply" if shape(other)? == output => {
                            self.apply(Op::Multiply, dy, &self.saved(other)?)?
                        }
                        _ => return None,
                    };
                    self.unbroadcast(key, output, &grad)?;
                }
            }
            GradOp::Unary1 { name, input } if name == "log" || name == "negate" => {
                let grad = self.apply(
                    if name == "log" {
                        Op::LogGrad
                    } else {
                        Op::Negate
                    },
                    dy,
                    &self.saved(input)?,
                )?;
                self.accumulate(input, grad)?;
            }
            GradOp::Unary1 { name, input } if name == "relu" => {
                let grad = self.apply(Op::ReluGrad, dy, &self.saved(input)?)?;
                self.accumulate(input, grad)?;
            }
            GradOp::BatchNorm {
                input,
                gamma,
                beta,
                epsilon,
            } => {
                let x = self.saved(input)?;
                let scale = self.saved(gamma)?;
                for (j, key) in [input, gamma, beta].into_iter().enumerate() {
                    if tracked(key) {
                        let op = Op::BatchNorm {
                            channels: output[1],
                            spatial: product(&output[2..]),
                            epsilon: *epsilon as f32,
                            gradient: j as u32 + 1,
                        };
                        let (grad, cmd) =
                            self.gpu.prepare_with_bias(op, &x, dy, Some(&scale)).ok()?;
                        self.commands.push(cmd);
                        self.accumulate(key, grad)?;
                    }
                }
            }
            GradOp::Softmax { input, axis } => {
                let grad = self.apply(
                    Op::SoftmaxGrad {
                        log: false,
                        width: output[*axis],
                        stride: product(&output[axis + 1..]),
                    },
                    dy,
                    &self.saved(id)?,
                )?;
                self.accumulate(input, grad)?;
            }
            GradOp::Transpose {
                input,
                axis_a,
                axis_b,
            } => {
                let (lo, hi) = ((*axis_a).min(*axis_b), (*axis_a).max(*axis_b));
                let grad = if lo == hi {
                    dy.clone()
                } else {
                    self.apply(
                        Op::Transpose([
                            output[lo],
                            product(&output[lo + 1..hi]),
                            output[hi],
                            product(&output[hi + 1..]),
                        ]),
                        dy,
                        dy,
                    )?
                };
                self.accumulate(input, grad)?;
            }
            GradOp::ShapePassthrough { input } => self.accumulate(input, dy.clone())?,
            GradOp::Reduce {
                name, input, axes, ..
            } if matches!(name.as_str(), "sum" | "mean") => {
                let src = shape(input)?;
                let (dims, mask, _) = axes_params(src, axes)?;
                let grad = self.apply(
                    Op::ExpandGrad {
                        rank: src.len(),
                        mask,
                        dims,
                        mean: name == "mean",
                    },
                    dy,
                    dy,
                )?;
                self.accumulate(input, grad)?;
            }
            GradOp::MatMul { left, right } | GradOp::Linear { left, right, .. } => {
                let &[m, k] = shape(left)? else {
                    return None;
                };
                let &[_, n] = shape(right)? else {
                    return None;
                };
                if tracked(left) {
                    let w = self.saved(right)?;
                    let grad = self.apply(
                        Op::MatmulGrad {
                            m,
                            k: n,
                            n: k,
                            transpose_left: false,
                        },
                        dy,
                        &w,
                    )?;
                    self.commands.last_mut()?.preserve_gradient(true);
                    self.accumulate(left, grad)?;
                }
                if tracked(right) {
                    let x = self.saved(left)?;
                    let grad = self.apply(
                        Op::MatmulGrad {
                            m: k,
                            k: m,
                            n,
                            transpose_left: true,
                        },
                        &x,
                        dy,
                    )?;
                    self.commands.last_mut()?.preserve_gradient(false);
                    self.accumulate(right, grad)?;
                }
                if let GradOp::Linear { bias: Some(b), .. } = op {
                    if tracked(b) {
                        self.unbroadcast(b, output, dy)?;
                    }
                }
            }
            GradOp::Conv2d {
                input,
                weight,
                bias,
                stride,
                padding,
                dilation,
                groups,
            } => {
                let window = Window {
                    input: shape(input)?.try_into().ok()?,
                    output: output.try_into().ok()?,
                    kernel: shape(weight)?[2..].try_into().ok()?,
                    stride: pair(stride),
                    padding: pair(padding),
                    dilation: pair(dilation),
                };
                for (key, other, weights) in [(input, weight, false), (weight, input, true)] {
                    if tracked(key) {
                        let grad = self.apply(
                            Op::ConvGrad {
                                window,
                                groups: *groups,
                                weights,
                            },
                            dy,
                            &self.saved(other)?,
                        )?;
                        self.accumulate(key, grad)?;
                    }
                }
                if let Some(b) = bias.as_ref().filter(|b| tracked(b)) {
                    let grad = self.sum_axes(dy, output, &[0, 2, 3])?;
                    self.accumulate(b, grad)?;
                }
            }
            GradOp::Pool2d {
                input,
                kernel,
                stride,
                padding,
                maximum,
                count_include_pad,
            } => {
                let window = Window {
                    input: shape(input)?.try_into().ok()?,
                    output: output.try_into().ok()?,
                    kernel: pair(kernel),
                    stride: pair(stride.as_deref().unwrap_or(kernel)),
                    padding: pair(padding),
                    dilation: [1, 1],
                };
                let grad = self.apply(
                    Op::PoolGrad {
                        window,
                        maximum: *maximum,
                        include_pad: *count_include_pad,
                    },
                    dy,
                    &self.saved(input)?,
                )?;
                self.accumulate(input, grad)?;
            }
            _ => return None,
        }
        Some(())
    }
}

impl Autograd {
    pub fn device_grad(
        &self,
        store: &TensorStore,
        gpu: &Rc<Gpu>,
        loss: &str,
        targets: &[&str],
    ) -> Result<Option<(Vec<DeviceTensor>, Vec<Command>)>> {
        let loss_tensor = store.entry(loss)?;
        if !loss_tensor.resident()
            || product(&loss_tensor.shape) != 1
            || gpu.resident_bytes() + 4 > RESIDENT_LIMIT
        {
            return Ok(None);
        }
        for id in targets {
            if !self.is_tracked(id) || store.entry(id)?.dtype != Dtype::F32 {
                return Ok(None);
            }
        }
        let mut pass = Reverse {
            gpu,
            store,
            commands: Vec::new(),
            gradients: HashMap::new(),
        };
        if self.seed.get().is_none() {
            let one = gpu
                .upload(&[1.])
                .map_err(|e| TensorCoreError::new("RT-GPU-002", e))?;
            let _ = self.seed.set(one);
        }
        let one = self.seed.get().unwrap();
        let seed = if gpu.native_half {
            let Some(scaled) = pass.apply(Op::ScaleLoss, one, one) else {
                return Ok(None);
            };
            scaled
        } else {
            one.clone()
        };
        pass.gradients.insert(loss.into(), seed);
        for (index, (id, op)) in self.nodes.iter().enumerate().rev() {
            let Some(dy) = pass.gradients.get(id).cloned() else {
                continue;
            };
            if !targets.contains(&id.as_str()) {
                pass.gradients.remove(id);
            }
            // Avoid dividing by probabilities rounded down to zero. Keep
            // the ordinary path if the probability gradient itself is requested.
            if let GradOp::Unary1 { name, input: prob } = op {
                if name == "log" && !targets.contains(&prob.as_str()) && index > 0 {
                    if let (prev, GradOp::Softmax { input, axis }) = &self.nodes[index - 1] {
                        if prev == prob && pass.saved(id).is_some() {
                            let Some(y) = pass.saved(prob) else {
                                return Ok(None);
                            };
                            let shape = &store.entry(prob)?.shape;
                            let op = Op::SoftmaxGrad {
                                log: true,
                                width: shape[*axis],
                                stride: product(&shape[axis + 1..]),
                            };
                            let Some(grad) = pass.apply(op, &dy, &y) else {
                                return Ok(None);
                            };
                            if pass.accumulate(input, grad).is_none() {
                                return Ok(None);
                            }
                            continue;
                        }
                    }
                }
            }
            if pass.node(id, op, &dy).is_none() {
                return Ok(None);
            }
        }
        let Some(mut results) = targets
            .iter()
            .map(|id| pass.gradients.get(*id).cloned())
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        if gpu.native_half {
            for result in &mut results {
                let Some(unscaled) = pass.apply(Op::Unscale, result, result) else {
                    return Ok(None);
                };
                *result = unscaled;
            }
        }
        Ok(Some((results, pass.commands)))
    }
}
