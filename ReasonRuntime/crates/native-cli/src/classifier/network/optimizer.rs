use super::*;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub(super) enum Method {
    Sgd,
    Momentum,
    Adam,
    Adamw,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    pub method: Method,
    pub rate: f64,
    pub beta1: f64,
    pub beta2: f64,
    pub epsilon: f64,
    pub decay: f64,
    pub clip: f64,
    pub every_steps: usize,
    pub every_epochs: usize,
    pub factor: f64,
}

impl Options {
    pub fn validate(&self) -> Result<()> {
        if self.rate <= 0.
            || self.epsilon <= 0.
            || self.decay < 0.
            || self.clip < 0.
            || !(0.0..1.).contains(&self.beta1)
            || !(0.0..1.).contains(&self.beta2)
            || self.factor <= 0.
            || self.factor > 1.
            || self.decay > 0. && self.method != Method::Adamw
        {
            return Err(bad("invalid optimizer settings"));
        }
        Ok(())
    }
    pub fn update(
        &self,
        params: &mut [Parameter],
        gradients: Vec<Vec<f64>>,
        step: usize,
        epoch: usize,
    ) -> Result<f64> {
        let exponent = step.checked_div(self.every_steps).unwrap_or(0)
            + epoch.checked_div(self.every_epochs).unwrap_or(0);
        let lr = self.rate * self.factor.powf(exponent as f64);
        let mut norm = 0_f64;
        for &g in gradients.iter().flatten() {
            if !g.is_finite() {
                return Err(bad("non-finite gradient"));
            }
            if self.clip > 0. {
                norm = norm.hypot(g);
            }
        }
        if !norm.is_finite() || lr <= 0. || !lr.is_finite() {
            return Err(bad("non-finite norm or invalid rate"));
        }
        let scale = if norm > self.clip {
            self.clip / norm
        } else {
            1.
        };
        let c1 = 1. - self.beta1.powf((step + 1) as f64);
        let c2 = 1. - self.beta2.powf((step + 1) as f64);
        for (p, gradient) in params.iter_mut().zip(gradients) {
            for (i, g) in gradient.into_iter().enumerate() {
                let g = g * scale;
                let w = &mut p.values[i];
                let m = &mut p.first[i];
                let v = &mut p.second[i];
                let delta = match self.method {
                    Method::Sgd => g,
                    Method::Momentum => {
                        *m = self.beta1 * *m + g;
                        *m
                    }
                    Method::Adam | Method::Adamw => {
                        *m = self.beta1 * *m + (1. - self.beta1) * g;
                        *v = self.beta2 * *v + (1. - self.beta2) * g * g;
                        *m / c1 / ((*v / c2).sqrt() + self.epsilon) + self.decay * *w
                    }
                };
                *w -= lr * delta;
                if !w.is_finite() || !m.is_finite() || !v.is_finite() {
                    return Err(bad("non-finite optimizer update"));
                }
            }
        }
        Ok(lr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(method: Method) -> Options {
        Options {
            method,
            rate: 0.05,
            beta1: 0.8,
            beta2: 0.95,
            epsilon: 1e-8,
            decay: 0.,
            clip: 0.,
            every_steps: 2,
            every_epochs: 3,
            factor: 0.5,
        }
    }
    fn parameter() -> Parameter {
        Parameter {
            name: "x".into(),
            shape: vec![1],
            values: vec![2.],
            first: vec![0.],
            second: vec![0.],
        }
    }
    #[test]
    fn optimizers_match_explicit_weighted_history() {
        for method in [Method::Sgd, Method::Momentum, Method::Adam, Method::Adamw] {
            let mut opt = options(method);
            if opt.method == Method::Adamw {
                opt.decay = 0.02
            }
            let mut params = [parameter()];
            let mut reference = 2.;
            let history = [0.3, -1.2, 0.45, 2.0, -0.7];
            for (i, &g) in history.iter().enumerate() {
                let rate = opt.update(&mut params, vec![vec![g]], i, i).unwrap();
                assert_eq!(rate, [0.05, 0.05, 0.025, 0.0125, 0.00625][i]);
                let sum = |beta: f64, square: bool| {
                    history[..=i]
                        .iter()
                        .rev()
                        .enumerate()
                        .map(|(j, v)| beta.powi(j as i32) * if square { v * v } else { *v })
                        .sum::<f64>()
                };
                let weights = |b: f64| (0..=i).map(|j| b.powi(j as i32)).sum::<f64>();
                let update = match opt.method {
                    Method::Sgd => g,
                    Method::Momentum => sum(0.8, false),
                    _ => {
                        (sum(0.8, false) / weights(0.8))
                            / ((sum(0.95, true) / weights(0.95)).sqrt() + 1e-8)
                    }
                };
                reference = reference * (1. - rate * opt.decay) - rate * update;
                assert!((params[0].values[0] - reference).abs() < 1e-12);
            }
        }
    }
    #[test]
    fn clip_and_reject_nonfinite() {
        let mut opt = options(Method::Sgd);
        opt.clip = 1.;
        let mut params = [parameter(), parameter()];
        opt.update(&mut params, vec![vec![3.], vec![4.]], 0, 0)
            .unwrap();
        assert_eq!([params[0].values[0], params[1].values[0]], [1.97, 1.96]);
        let mut p = [parameter()];
        assert!(opt.update(&mut p, vec![vec![f64::NAN]], 0, 0).is_err());
        opt.clip = 0.;
        opt.rate = 2.;
        assert!(opt.update(&mut p, vec![vec![f64::MAX]], 0, 0).is_err());
    }
}
