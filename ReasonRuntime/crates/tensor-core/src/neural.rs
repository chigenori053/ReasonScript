//! CPU neural operators. Keep only the operator and input handles on tape.
//! Dropout regenerates the same counter-based mask during backpropagation.
use crate::{GradOp, Result, TensorCoreError, TensorStore};

#[derive(Clone, Debug)]
pub enum Activation {
    Relu,
    Sigmoid,
    Tanh,
    Gelu,
    Leaky(f64),
    Clip(f64, f64),
    Dropout(f64, bool, i64, i64),
    LogSoftmax,
    CrossEntropy(String),
}

// SplitMix64 finalizer with a counter per element and a distinct stream per update.
fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}
fn mask_unit(seed: i64, stream: i64, index: usize) -> f64 {
    let key = mix((seed as u64).wrapping_add(0x9e3779b97f4a7c15) ^ mix(stream as u64));
    (mix(key.wrapping_add(index as u64)) >> 11) as f64 / (1u64 << 53) as f64
}
fn invalid(msg: &str) -> TensorCoreError {
    TensorCoreError::new("TSF-015", msg)
}
fn log_probs(row: &[f64], out: &mut [f64]) {
    let max = row.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let z = row.iter().map(|v| (v - max).exp()).sum::<f64>().ln();
    for (x, y) in row.iter().zip(out) {
        *y = (x - max) - z;
    }
}

impl Activation {
    fn element(&self, x: f64, i: usize) -> Result<(f64, f64)> {
        Ok(match *self {
            Self::Relu => (x.max(0.), if x > 0. { 1. } else { 0. }),
            Self::Sigmoid => {
                let y = 1. / (1. + (-x).exp());
                (y, y * (1. - y))
            }
            Self::Tanh => {
                let y = x.tanh();
                (y, 1. - y * y)
            }
            Self::Gelu => {
                let a = (2. / std::f64::consts::PI).sqrt();
                let b = 0.044715;
                let t = (a * x * (1. + b * x * x)).tanh();
                (
                    0.5 * x * (1. + t),
                    0.5 * (1. + t + x * (1. - t * t) * a * (1. + 3. * b * x * x)),
                )
            }
            Self::Leaky(a) if a.is_finite() && a >= 0. => {
                if x > 0. {
                    (x, 1.)
                } else {
                    (x * a, a)
                }
            }
            Self::Clip(lo, hi) if lo <= hi && lo.is_finite() && hi.is_finite() => {
                (x.clamp(lo, hi), if x > lo && x < hi { 1. } else { 0. })
            }
            Self::Dropout(p, training, seed, stream)
                if (0.0..1.0).contains(&p) && seed >= 0 && stream >= 0 =>
            {
                let scale = if !training || p == 0. {
                    1.
                } else if mask_unit(seed, stream, i) < p {
                    0.
                } else {
                    1. / (1. - p)
                };
                (x * scale, scale)
            }
            _ => return Err(invalid("invalid activation parameters")),
        })
    }

    pub fn apply(self, store: &mut TensorStore, input: &str) -> Result<String> {
        let x = store.get(input)?;
        let mut shape = x.shape.clone();
        let mut values = vec![0.; x.data.len()];
        if matches!(self, Self::LogSoftmax | Self::CrossEntropy(_)) {
            let [n, k] = shape.as_slice() else {
                return Err(invalid("expected matrix of logits"));
            };
            if *n == 0 || *k == 0 {
                return Err(invalid("empty logits"));
            }
            for (r, o) in x.data.chunks_exact(*k).zip(values.chunks_exact_mut(*k)) {
                log_probs(r, o)
            }
            if let Self::CrossEntropy(labels) = &self {
                let y = store.get(labels)?;
                if y.shape != shape
                    || y.data.chunks_exact(*k).any(|row| {
                        row.iter().any(|v| !v.is_finite() || *v < 0.)
                            || (row.iter().sum::<f64>() - 1.).abs() > 1e-6
                    })
                {
                    return Err(invalid("expected matching probability targets"));
                }
                let loss = -values.iter().zip(&y.data).map(|(a, b)| a * b).sum::<f64>() / *n as f64;
                values = vec![loss];
                shape.clear();
            }
        } else {
            for (i, v) in values.iter_mut().enumerate() {
                *v = self.element(x.data[i], i)?.0;
            }
        }
        if !matches!(x.dtype, crate::Dtype::F32 | crate::Dtype::F64)
            || values.iter().any(|v| !v.is_finite())
        {
            return Err(invalid("expected finite floating-point tensor"));
        }
        store.insert_with_grad(
            shape,
            x.dtype,
            values,
            GradOp::Activation {
                input: input.into(),
                op: self,
            },
        )
    }
    pub(crate) fn backward(
        &self,
        store: &TensorStore,
        input: &str,
        up: &[f64],
    ) -> Result<Vec<(String, Vec<f64>)>> {
        let x = store.get(input)?;
        let mut dx = vec![0.; x.data.len()];
        let mut result = vec![];
        if matches!(self, Self::LogSoftmax | Self::CrossEntropy(_)) {
            let k = x.shape[1];
            let mut logp = vec![0.; k];
            let mut dy = Vec::new();
            for (i, (row, out)) in x
                .data
                .chunks_exact(k)
                .zip(dx.chunks_exact_mut(k))
                .enumerate()
            {
                log_probs(row, &mut logp);
                if let Self::CrossEntropy(labels) = self {
                    let y = &store.get(labels)?.data[i * k..(i + 1) * k];
                    let scale = up[0] / x.shape[0] as f64;
                    let mass = y.iter().sum::<f64>();
                    for j in 0..k {
                        out[j] = scale * (mass * logp[j].exp() - y[j]);
                        dy.push(-scale * logp[j]);
                    }
                } else {
                    let g = &up[i * k..(i + 1) * k];
                    let sum = g.iter().sum::<f64>();
                    for j in 0..k {
                        out[j] = g[j] - logp[j].exp() * sum;
                    }
                }
            }
            if let Self::CrossEntropy(labels) = self {
                result.push((labels.clone(), dy));
            }
        } else {
            for (i, v) in dx.iter_mut().enumerate() {
                *v = up[i] * self.element(x.data[i], i)?.1;
            }
        }
        result.push((input.into(), dx));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dtype;
    #[test]
    fn stable_logits_and_dropout() {
        let mut s = TensorStore::new();
        let x = s
            .insert(vec![1, 2], Dtype::F64, vec![10000., -10000.])
            .unwrap();
        let y = s.insert(vec![1, 2], Dtype::F64, vec![0., 1.]).unwrap();
        let loss = Activation::CrossEntropy(y).apply(&mut s, &x).unwrap();
        assert_eq!(s.get(&loss).unwrap().data, [20000.]);
        let input = s.insert(vec![64], Dtype::F64, vec![1.; 64]).unwrap();
        let mut dropout = |train, stream| {
            let out = Activation::Dropout(0.5, train, 11, stream)
                .apply(&mut s, &input)
                .unwrap();
            s.get(&out).unwrap().data.clone()
        };
        assert_eq!(dropout(false, 0), [1.; 64]);
        assert_eq!(dropout(true, 1), dropout(true, 1));
        assert_ne!(dropout(true, 1), dropout(true, 2));
        assert!(Activation::Dropout(1., true, 0, 0)
            .apply(&mut s, &input)
            .is_err());
    }
}
