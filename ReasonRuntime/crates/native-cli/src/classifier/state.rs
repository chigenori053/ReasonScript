//! Build a private generation, then atomically switch a single checked pointer.
use super::*;
const WEIGHTS: [&str; 4] = ["w.rstensor", "b.rstensor", "v.rstensor", "c.rstensor"];

#[derive(Serialize, Deserialize)]
pub struct State {
    schema: String,
    source: String,
    data: String,
    pub spec: Spec,
    pub mean: Vec<f64>,
    pub scale: Vec<f64>,
    epoch: usize,
    offset: usize,
    updates: usize,
    weights: Vec<String>,
}
impl State {
    pub fn check(&self, d: &Dataset) -> Result<()> {
        if self.data != d.digest || self.mean != d.mean || self.scale != d.scale {
            return Err(bad("dataset or normalization mismatch"));
        }
        Ok(())
    }
}

pub fn publish(dir: &Path, file: &str, bytes: &[u8]) -> Result<()> {
    let path = child(dir, file)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io_error)?;
    tmp.write_all(bytes).map_err(io_error)?;
    tmp.as_file().sync_all().map_err(io_error)?;
    tmp.persist(path).map_err(|e| io_error(e.error))?;
    Ok(())
}
fn digests(dir: &Path, max: usize) -> Result<Vec<String>> {
    WEIGHTS
        .iter()
        .map(|name| Ok(hash(&bounded_read(&child(dir, name)?, max)?)))
        .collect()
}
pub fn load(model: &Path, s: &Session) -> Result<(PathBuf, State)> {
    let pointer: Value =
        serde_json::from_slice(&bounded_read(&child(model, "current.json")?, 4096)?)
            .map_err(bad)?;
    let dir = child(
        model,
        pointer["generation"]
            .as_str()
            .ok_or_else(|| bad("missing generation"))?,
    )?;
    let bytes = bounded_read(&child(&dir, "state.json")?, 1 << 20)?;
    if pointer["sha256"] != hash(&bytes) {
        return Err(bad("state checksum mismatch"));
    }
    let state: State = serde_json::from_slice(&bytes).map_err(bad)?;
    if state.schema != "classifier/1"
        || state.source != s.source
        || state.weights != digests(&dir, s.budget.file)?
        || !(2..=32).contains(&state.spec.classes)
        || state.spec.batch_size == 0
    {
        return Err(bad("incompatible model or damaged weights"));
    }
    Ok((dir, state))
}

impl Session {
    pub fn fit(&self, model: &Path, cfg: &Train, d: &Dataset) -> Result<Value> {
        let spec = &cfg.spec;
        let staging = tempfile::Builder::new()
            .prefix("generation-")
            .tempdir_in(model)
            .map_err(io_error)?;
        let path = staging.path();
        let per_epoch = d.train.div_ceil(spec.batch_size);
        let mut state = if cfg.resume {
            let (previous, state) = load(model, self)?;
            state.check(d)?;
            if state.spec != *spec
                || state.epoch != state.updates / per_epoch
                || state.offset != state.updates % per_epoch * spec.batch_size
            {
                return Err(bad("training configuration or cursor mismatch"));
            }
            for name in WEIGHTS {
                fs::copy(previous.join(name), path.join(name)).map_err(io_error)?;
            }
            state
        } else {
            State {
                schema: "classifier/1".into(),
                source: self.source.clone(),
                data: d.digest.clone(),
                spec: spec.clone(),
                mean: d.mean.clone(),
                scale: d.scale.clone(),
                epoch: 0,
                offset: 0,
                updates: 0,
                weights: vec![],
            }
        };
        let remaining = (cfg.epochs * per_epoch).saturating_sub(state.updates);
        let steps = cfg.max_steps.unwrap_or(remaining).min(remaining);
        if steps == 0 {
            return Err(bad("target epoch already reached"));
        }
        d.write_training(path, spec, &self.budget)?;
        let args = json!({"width":d.mean.len(),"classes":spec.classes,"count":d.train,"seed":spec.seed,
            "batch":spec.batch_size,"rate":spec.learning_rate,"epoch":state.epoch,"offset":state.offset,
            "steps":steps,"resume":cfg.resume});
        let fit = self.call(path, "Fit", args)?;
        for name in ["features.rstensor", "labels.rstensor"] {
            fs::remove_file(path.join(name)).map_err(io_error)?;
        }
        state.updates += steps;
        state.epoch = state.updates / per_epoch;
        state.offset = state.updates % per_epoch * spec.batch_size;
        state.weights = digests(path, self.budget.file)?;
        let bytes = serde_json::to_vec(&state).map_err(bad)?;
        fs::write(path.join("state.json"), &bytes).map_err(io_error)?;
        let pointer =
            json!({"generation":path.file_name().unwrap().to_str().unwrap(),"sha256":hash(&bytes)});
        publish(
            model,
            "current.json",
            &serde_json::to_vec(&pointer).map_err(bad)?,
        )?;
        let _ = staging.keep();
        Ok(
            json!({"loss":fit["value"],"epoch":state.epoch,"offset":state.offset,"updates":state.updates,"runtime":fit["runtime"],"train":d.train,"dataset":d.digest}),
        )
    }
}
