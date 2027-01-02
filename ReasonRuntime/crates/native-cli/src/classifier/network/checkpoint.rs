use super::*;
use reasonscript_tensor_core::{io::decode, Dtype};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
struct Manifest {
    schema: String,
    source: String,
    layers: Vec<Layer>,
    state: State,
    files: BTreeMap<String, String>,
}

fn slots<'a>(
    params: &'a mut [Parameter],
    best: &'a mut [Parameter],
) -> impl Iterator<Item = (String, &'a [usize], &'a mut Vec<f64>)> {
    params.iter_mut().zip(best).flat_map(|(p, b)| {
        let shape = p.shape.as_slice();
        [
            ("value", &mut p.values),
            ("first", &mut p.first),
            ("second", &mut p.second),
            ("best", &mut b.values),
        ]
        .map(|(key, values)| (format!("{key}_{}.rstensor", p.name), shape, values))
    })
}

pub(super) fn save(
    model: &Path,
    s: &Session,
    net: &Network,
    state: State,
    params: &mut [Parameter],
    best: &mut [Parameter],
) -> Result<()> {
    let tmp = tempfile::Builder::new()
        .prefix("generation-")
        .tempdir_in(model)
        .map_err(io_error)?;
    let mut files = BTreeMap::new();
    for (name, shape, values) in slots(params, best) {
        let bytes = data::encode(shape.to_vec(), values.clone(), &s.budget)?;
        fs::write(tmp.path().join(&name), &bytes).map_err(io_error)?;
        files.insert(name, hash(&bytes));
    }
    let manifest = Manifest {
        schema: "classifier/2".into(),
        source: s.source.clone(),
        layers: net.layers.clone(),
        state,
        files,
    };
    let bytes = serde_json::to_vec(&manifest).map_err(bad)?;
    if bytes.len() > s.budget.file.min(8 << 20) {
        return Err(bad("checkpoint manifest exceeds budget"));
    }
    fs::write(tmp.path().join("manifest.json"), &bytes).map_err(io_error)?;
    let pointer =
        json!({"generation":tmp.path().file_name().and_then(|n|n.to_str()),"sha256":hash(&bytes)});
    state::publish(
        model,
        "current.json",
        &serde_json::to_vec(&pointer).map_err(bad)?,
    )?;
    let _ = tmp.keep();
    Ok(())
}

pub(super) fn load(
    model: &Path,
    s: &Session,
    net: &Network,
) -> Result<(State, Vec<Parameter>, Vec<Parameter>)> {
    let pointer: Value =
        serde_json::from_slice(&bounded_read(&child(model, "current.json")?, 4096)?)
            .map_err(bad)?;
    let dir = child(
        model,
        pointer["generation"]
            .as_str()
            .ok_or_else(|| bad("missing generation"))?,
    )?;
    let bytes = bounded_read(&child(&dir, "manifest.json")?, s.budget.file.min(8 << 20))?;
    if pointer["sha256"] != hash(&bytes) {
        return Err(bad("manifest checksum mismatch"));
    }
    let mut m: Manifest = serde_json::from_slice(&bytes).map_err(bad)?;
    if m.schema != "classifier/2"
        || m.source != s.source
        || m.layers != net.layers
        || m.state.mean.len() != net.layers[0].inputs
        || m.state.scale.len() != m.state.mean.len()
        || m.state.scale.iter().any(|v| *v <= 0.)
        || m.state.epoch != m.state.history.len()
        || m.state.best_epoch > m.state.epoch
        || (m.state.epoch > 0 && m.state.best_epoch == 0)
        || m.state.steps > 10_000_000_000
        || m.state.epoch > 10000
    {
        return Err(bad("checkpoint model mismatch"));
    }
    m.state.cfg.validate()?;
    let mut params = net.parameters(m.state.cfg.seed)?;
    let mut best = params.clone();
    for (name, shape, values) in slots(&mut params, &mut best) {
        let bytes = bounded_read(&child(&dir, &name)?, s.budget.file)?;
        if m.files.remove(&name) != Some(hash(&bytes)) {
            return Err(bad("bad parameter checksum"));
        }
        let t = decode(&bytes).map_err(engine::core)?;
        if t.shape != shape || t.dtype != Dtype::F64 || t.data.iter().any(|x| !x.is_finite()) {
            return Err(bad("bad parameter metadata"));
        }
        *values = t.data;
    }
    if !m.files.is_empty() {
        return Err(bad("unexpected checkpoint files"));
    }
    Ok((m.state, params, best))
}
