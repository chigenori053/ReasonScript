//! The public Classifier::Model function describes a sequence of dense layers.
//! A fresh tape on each update bounds activation lifetime independently of epochs.
mod checkpoint;
mod engine;
mod optimizer;
mod scoring;
use super::*;
use engine::{Layer, Network, Parameter};
use reasonscript_tensor_core::TensorPolicy;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Config {
    seed: i64,
    batch: usize,
    validation_percent: u32,
    optimizer: optimizer::Options,
    patience: usize,
    min_delta: f64,
    #[serde(default)]
    scale_floor: f64,
    #[serde(default)]
    shuffle_labels: bool,
}
impl Config {
    fn validate(&self) -> Result<()> {
        if self.seed < 0
            || !(1..=1_000_000).contains(&self.batch)
            || !(1..100).contains(&self.validation_percent)
            || self.scale_floor < 0.
            || self.min_delta < 0.
        {
            return Err(bad("invalid training settings"));
        }
        self.optimizer.validate()
    }
    fn dataset(&self, s: &Session, classes: usize, file: &Path) -> Result<Dataset> {
        self.validate()?;
        let spec = Spec {
            seed: self.seed,
            split: [100 - self.validation_percent, self.validation_percent, 0],
            batch_size: self.batch,
            learning_rate: self.optimizer.rate,
            classes,
            shuffle_labels: self.shuffle_labels,
        };
        let mut d = Dataset::split(file, &spec, &s.budget, true)?;
        for v in &mut d.scale {
            *v = v.max(self.scale_floor);
        }
        Ok(d)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fit {
    dataset: String,
    config: Config,
    epochs: usize,
    max_steps: Option<usize>,
    #[serde(default)]
    resume: bool,
}
#[derive(Serialize, Deserialize)]
struct Epoch {
    epoch: usize,
    rate: f64,
    training_loss: f64,
    validation_loss: f64,
    validation_accuracy: f64,
}
#[derive(Serialize, Deserialize)]
struct State {
    cfg: Config,
    digest: String,
    mean: Vec<f64>,
    scale: Vec<f64>,
    epoch: usize,
    steps: usize,
    offset: usize,
    loss_sum: f64,
    best_epoch: usize,
    reference: Option<f64>,
    stale: usize,
    history: Vec<Epoch>,
}
impl State {
    fn stopped(&self) -> bool {
        self.cfg.patience > 0 && self.stale >= self.cfg.patience
    }
}

impl Network {
    fn fit(&self, s: &Session, model: &Path, root: &Path, f: Fit, limit: usize) -> Result<Value> {
        if !(1..=10000).contains(&f.epochs) || f.max_steps == Some(0) {
            return Err(bad("invalid epochs or max_steps"));
        }
        let d = f
            .config
            .dataset(s, self.classes(), &child(root, &f.dataset)?)?;
        if d.mean.len() != self.layers[0].inputs {
            return Err(bad("input layer width mismatch"));
        }
        let per = d.train.div_ceil(f.config.batch);
        let (mut state, mut params, mut best) = if f.resume {
            let (st, p, b) = checkpoint::load(model, s, self)?;
            if st.cfg != f.config
                || st.digest != d.digest
                || st.steps / per != st.epoch
                || st.offset != st.steps % per * f.config.batch
                || st.mean != d.mean
                || st.scale != d.scale
            {
                return Err(bad("incompatible training state"));
            }
            (st, p, b)
        } else {
            let p = self.parameters(f.config.seed)?;
            (
                State {
                    cfg: f.config,
                    digest: d.digest.clone(),
                    mean: d.mean.clone(),
                    scale: d.scale.clone(),
                    epoch: 0,
                    steps: 0,
                    offset: 0,
                    loss_sum: 0.,
                    best_epoch: 0,
                    reference: None,
                    stale: 0,
                    history: vec![],
                },
                p.clone(),
                p,
            )
        };
        let updates = (per * f.epochs)
            .saturating_sub(state.steps)
            .min(f.max_steps.unwrap_or(usize::MAX));
        if updates == 0 || updates > limit || state.stopped() {
            return Err(bad(
                "already stopped, target reached or loop budget exceeded",
            ));
        }
        let seed = state.cfg.seed;
        let labels = if state.cfg.shuffle_labels {
            data::permutation(d.train, seed, 1)?
        } else {
            (0..d.train).collect()
        };
        let mut order = vec![];
        let mut rate = 0.;
        for _ in 0..updates {
            if order.is_empty() {
                order = data::permutation(d.train, seed, 2 + state.epoch as i64)?;
            }
            let end = (state.offset + state.cfg.batch).min(d.train);
            let n = end - state.offset;
            s.budget.tensor(n * self.classes())?;
            let mut x = Vec::with_capacity(n * d.mean.len());
            let mut y = vec![0.; n * self.classes()];
            for (i, &pos) in order[state.offset..end].iter().enumerate() {
                x.extend(normalize(&d.rows[d.ids[pos]], &state.mean, &state.scale)?);
                y[i * self.classes() + d.labels[d.ids[labels[pos]]]] = 1.;
            }
            let (loss, lr) = self.train(&mut params, x, y, &state)?;
            rate = lr;
            state.steps += 1;
            state.offset = end;
            state.loss_sum += loss * n as f64;
            if !state.loss_sum.is_finite() {
                return Err(bad("non-finite loss"));
            }
            if end != d.train {
                continue;
            }
            let report = self.score(&params, &state, &d.rows, &d.labels, &d.ids[d.train..])?;
            let val = report["loss"]
                .as_f64()
                .ok_or_else(|| bad("invalid validation loss"))?;
            state.epoch += 1;
            if state.best_epoch == 0 || val < state.history[state.best_epoch - 1].validation_loss {
                best.clone_from(&params);
                state.best_epoch = state.epoch;
            }
            if state
                .reference
                .is_none_or(|prev| prev - val > state.cfg.min_delta)
            {
                state.reference = Some(val);
                state.stale = 0;
            } else {
                state.stale += 1;
            }
            state.history.push(Epoch {
                epoch: state.epoch,
                rate,
                training_loss: state.loss_sum / d.train as f64,
                validation_loss: val,
                validation_accuracy: report["accuracy"].as_f64().unwrap(),
            });
            state.offset = 0;
            state.loss_sum = 0.;
            order.clear();
            if state.stopped() {
                break;
            }
        }
        let report = json!({"train":d.train,"validation":d.validation,"steps":state.steps,"offset":state.offset,"epoch":state.epoch,"rate":rate,"history":state.history,"best_epoch":state.best_epoch,"stopped":state.stopped(),"parameters":params.iter().map(|p|&p.name).collect::<Vec<_>>()});
        if !model.exists() {
            fs::create_dir(model).map_err(io_error)?;
        }
        checkpoint::save(model, s, self, state, &mut params, &mut best)?;
        Ok(report)
    }
}

pub(super) fn run(
    s: &Session,
    root: &Path,
    model: &Path,
    entry: &str,
    input: Value,
    limits: &Value,
) -> Result<Value> {
    let raw = s.call(root, "Model", json!({}))?;
    let layers = raw["value"]
        .as_array()
        .ok_or_else(|| bad("expected Layer array"))?
        .iter()
        .map(|v| serde_json::from_value(v["fields"].clone()).map_err(bad))
        .collect::<Result<Vec<_>>>()?;
    let cap = |key: &str| limits[key].as_u64().unwrap_or(0) as usize;
    let policy = TensorPolicy {
        max_rank: cap("max_rank"),
        max_shape_dimension: cap("max_shape_dimension"),
        max_live_tensors: cap("max_live_tensors"),
        max_elements: s.budget.elements,
        max_tensor_bytes: s.budget.bytes,
        max_autograd_nodes: cap("max_autograd_nodes"),
        max_saved_tensor_bytes: cap("max_saved_tensor_bytes"),
        ..Default::default()
    };
    let net = Network {
        layers,
        policy,
        managed: limits["max_managed_bytes"].as_u64(),
    };
    net.validate()?;
    if entry == "Fit" {
        return net.fit(
            s,
            model,
            root,
            serde_json::from_value(input).map_err(bad)?,
            cap("max_loop_iterations"),
        );
    }
    let (state, current, best) = checkpoint::load(model, s, &net)?;
    let params = if state.best_epoch == 0 || input["latest"] == true {
        &current
    } else {
        &best
    };
    match entry {
        "Evaluate" => {
            let file = child(
                root,
                input["dataset"]
                    .as_str()
                    .ok_or_else(|| bad("dataset required"))?,
            )?;
            match input["partition"].as_str() {
                Some("validation") => {
                    let d = state.cfg.dataset(s, net.classes(), &file)?;
                    if state.digest != d.digest {
                        return Err(bad("training dataset mismatch"));
                    }
                    net.score(params, &state, &d.rows, &d.labels, &d.ids[d.train..])
                }
                Some("test") => {
                    let (x, y, digest) = data::external(&file, &s.budget, net.classes())?;
                    if digest == state.digest {
                        return Err(bad("test requires separate data"));
                    }
                    net.score(params, &state, &x, &y, &(0..x.len()).collect::<Vec<_>>())
                }
                _ => Err(bad("choose validation or test")),
            }
        }
        "Predict" | "Assess" => net.predict(s, root, params, &state, input, entry == "Assess"),
        _ => Err(bad("unknown network entry")),
    }
}
