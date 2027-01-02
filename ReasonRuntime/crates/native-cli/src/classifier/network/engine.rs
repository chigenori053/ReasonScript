//! One short-lived autograd tape per batch. Only named parameters survive an update.
use super::*;
use reasonscript_tensor_core::{
    neural::Activation, ops, rng, Dtype, GradOp, TensorCoreError, TensorStore,
};
pub(super) fn core(e: TensorCoreError) -> Error {
    error(3, &e.code, e.message)
}

#[derive(Deserialize, Serialize, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Layer {
    pub name: String,
    pub inputs: usize,
    pub outputs: usize,
    pub activation: String,
    pub dropout: f64,
}
impl Layer {
    fn activation(&self) -> Result<Option<Activation>> {
        Ok(Some(match self.activation.as_str() {
            "linear" => return Ok(None),
            "relu" => Activation::Relu,
            "tanh" => Activation::Tanh,
            "sigmoid" => Activation::Sigmoid,
            "gelu" => Activation::Gelu,
            "leaky_relu" => Activation::Leaky(0.01),
            _ => return Err(bad("unknown activation")),
        }))
    }
}
#[derive(Clone)]
pub(super) struct Parameter {
    pub name: String,
    pub shape: Vec<usize>,
    pub values: Vec<f64>,
    pub first: Vec<f64>,
    pub second: Vec<f64>,
}

pub(super) struct Network {
    pub layers: Vec<Layer>,
    pub policy: TensorPolicy,
    pub managed: Option<u64>,
}
impl Network {
    pub fn classes(&self) -> usize {
        self.layers.last().unwrap().outputs
    }
    pub fn validate(&self) -> Result<()> {
        let mut names = std::collections::HashSet::new();
        let mut total = 0usize;
        let mut width = None;
        for l in &self.layers {
            if l.name.is_empty()
                || l.name.len() > 64
                || !l
                    .name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || !names.insert(l.name.to_ascii_lowercase())
                || !(1..=4096).contains(&l.inputs)
                || !(1..=4096).contains(&l.outputs)
                || width.is_some_and(|w| l.inputs != w)
                || !(0.0..1.).contains(&l.dropout)
            {
                return Err(bad("duplicate name or invalid layer dimensions/dropout"));
            }
            l.activation()?;
            width = Some(l.outputs);
            total += (l.inputs + 1) * l.outputs;
        }
        let last = self.layers.last().ok_or_else(|| bad("empty model"))?;
        if self.layers.len() > 64
            || last.activation != "linear"
            || last.dropout != 0.
            || !(2..=32).contains(&last.outputs)
            || total > self.policy.max_elements.min(2_000_000)
            || total > self.policy.max_tensor_bytes / 8
        {
            return Err(bad(
                "expected linear logits or smaller model within tensor budget",
            ));
        }
        Ok(())
    }
    pub fn parameters(&self, seed: i64) -> Result<Vec<Parameter>> {
        let mut out = vec![];
        for (i, l) in self.layers.iter().enumerate() {
            for (suffix, shape) in [
                ("weight", vec![l.inputs, l.outputs]),
                ("bias", vec![l.outputs]),
            ] {
                let n = shape.iter().product();
                let values = if suffix == "weight" {
                    rng::normal(
                        0.,
                        (2. / (l.inputs + l.outputs) as f64).sqrt(),
                        seed,
                        i as i64,
                        n,
                    )
                    .map_err(core)?
                } else {
                    vec![0.; n]
                };
                out.push(Parameter {
                    name: format!("{}_{}", l.name, suffix),
                    shape,
                    values,
                    first: vec![0.; n],
                    second: vec![0.; n],
                });
            }
        }
        Ok(out)
    }
    fn forward(
        &self,
        params: &[Parameter],
        x: Vec<f64>,
        train: Option<(i64, usize)>,
    ) -> Result<(TensorStore, String, Vec<String>)> {
        let mut store = TensorStore::new();
        store.set_managed_limit(self.managed);
        store.configure_context(self.policy.clone(), PathBuf::new(), false, false);
        let width = self.layers[0].inputs;
        let count = x.len() / width;
        let mut input = store
            .insert(vec![count, width], Dtype::F64, x)
            .map_err(core)?;
        let mut ids = vec![];
        for p in params {
            let id = store
                .insert(p.shape.clone(), Dtype::F64, p.values.clone())
                .map_err(core)?;
            if train.is_some() {
                store.autograd.mark_parameter(&id);
            }
            ids.push(id);
        }
        for (i, l) in self.layers.iter().enumerate() {
            if count * l.outputs
                > self
                    .policy
                    .max_elements
                    .min(self.policy.max_tensor_bytes / 8)
            {
                return Err(bad("batch exceeds tensor budget"));
            }
            let w = &ids[2 * i];
            let b = &ids[2 * i + 1];
            let (shape, dtype, mut values) = ops::matmul(
                store.get(&input).map_err(core)?,
                store.get(w).map_err(core)?,
            )
            .map_err(core)?;
            let bias = &store.get(b).map_err(core)?.data;
            for row in values.chunks_exact_mut(l.outputs) {
                for (x, y) in row.iter_mut().zip(bias) {
                    *x += y;
                }
            }
            input = store
                .insert_with_grad(
                    shape,
                    dtype,
                    values,
                    GradOp::Linear {
                        left: input,
                        right: w.clone(),
                        bias: Some(b.clone()),
                    },
                )
                .map_err(core)?;
            if let Some(op) = l.activation()? {
                input = op.apply(&mut store, &input).map_err(core)?;
            }
            if let Some((seed, step)) = train {
                if l.dropout > 0. {
                    input = Activation::Dropout(l.dropout, true, seed, (step * 64 + i) as i64)
                        .apply(&mut store, &input)
                        .map_err(core)?;
                }
            }
        }
        Ok((store, input, ids))
    }
    pub fn train(
        &self,
        params: &mut [Parameter],
        x: Vec<f64>,
        targets: Vec<f64>,
        state: &State,
    ) -> Result<(f64, f64)> {
        let (mut store, id, ids) = self.forward(params, x, Some((state.cfg.seed, state.steps)))?;
        let y = store
            .insert(
                vec![targets.len() / self.classes(), self.classes()],
                Dtype::F64,
                targets,
            )
            .map_err(core)?;
        let loss = Activation::CrossEntropy(y)
            .apply(&mut store, &id)
            .map_err(core)?;
        let gradients = store
            .autograd
            .grad(
                &store,
                &loss,
                &ids.iter().map(String::as_str).collect::<Vec<_>>(),
            )
            .map_err(core)?;
        let rate = state.cfg.optimizer.update(
            params,
            gradients.into_iter().map(|g| g.2).collect(),
            state.steps,
            state.epoch,
        )?;
        Ok((store.get(&loss).map_err(core)?.data[0], rate))
    }
    pub fn log_probs(&self, params: &[Parameter], x: Vec<f64>) -> Result<Vec<f64>> {
        let (mut store, id, _) = self.forward(params, x, None)?;
        let log = Activation::LogSoftmax
            .apply(&mut store, &id)
            .map_err(core)?;
        Ok(store.get(&log).map_err(core)?.data.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_forward_and_backward_bound_live_tape() {
        let net = Network {
            layers: vec![
                Layer {
                    name: "one".into(),
                    inputs: 2,
                    outputs: 3,
                    activation: "relu".into(),
                    dropout: 0.2,
                },
                Layer {
                    name: "two".into(),
                    inputs: 3,
                    outputs: 2,
                    activation: "linear".into(),
                    dropout: 0.,
                },
            ],
            managed: None,
            policy: TensorPolicy {
                max_live_tensors: 12,
                max_autograd_nodes: 5,
                ..Default::default()
            },
        };
        let mut params = net.parameters(11).unwrap();
        let mut state=State{cfg:serde_json::from_value(json!({"seed":11,"batch":1,"validation_percent":10,
            "patience":0,"min_delta":0.,"optimizer":{"method":"adam","rate":0.001,"beta1":0.9,"beta2":0.999,
            "epsilon":1e-8,"decay":0.,"clip":0.,"every_steps":0,"every_epochs":0,"factor":1.}})).unwrap(),
            history:vec![],digest:String::new(),mean:vec![0.;2],scale:vec![1.;2],epoch:0,offset:0,steps:0,
            loss_sum:0.,reference:None,stale:0,best_epoch:0};
        for i in 0..10000 {
            state.steps = i;
            net.train(&mut params, vec![0.1, 0.3], vec![1., 0.], &state)
                .unwrap();
        }
        let expected = net.log_probs(&params, vec![0.1, 0.3]).unwrap();
        for _ in 0..10000 {
            let (store, _, _) = net.forward(&params, vec![0.1, 0.3], None).unwrap();
            assert_eq!(store.autograd.node_count(), 0);
            assert_eq!(store.metadata().len(), 8);
            assert_eq!(net.log_probs(&params, vec![0.1, 0.3]).unwrap(), expected);
        }
    }
}
