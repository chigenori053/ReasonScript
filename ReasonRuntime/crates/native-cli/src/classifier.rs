//! Dataset and checkpoint adapter for the Classifier source ABI.
//! Legacy VM entries and a declarative dense network backed by the CPU Tensor store.
mod data;
mod network;
mod state;
use super::*;
use data::{normalize, Dataset};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;

fn bad(e: impl ToString) -> Error {
    error(2, "MODEL-001", e)
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Deserialize, Serialize, PartialEq, Clone)]
struct Spec {
    classes: usize,
    seed: i64,
    split: [u32; 3],
    batch_size: usize,
    learning_rate: f64,
    #[serde(default)]
    shuffle_labels: bool,
}

#[derive(Deserialize)]
struct Train {
    dataset: String,
    #[serde(flatten)]
    spec: Spec,
    epochs: usize,
    #[serde(default)]
    resume: bool,
    max_steps: Option<usize>,
}

struct Budget {
    file: usize,
    elements: usize,
    bytes: usize,
    inline: usize,
}
impl Budget {
    fn tensor(&self, count: usize) -> Result<()> {
        if count > self.elements || count > self.bytes / 8 {
            return Err(bad("dataset exceeds tensor budget"));
        }
        Ok(())
    }
}

// Restrict all adapter-selected names to a single child of a trusted directory.
fn child(root: &Path, name: &str) -> Result<PathBuf> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':'])
        || name.ends_with(['.', ' '])
    {
        return Err(bad("expected a plain file or directory name"));
    }
    let path = root.join(name);
    match path.symlink_metadata() {
        Ok(m) => {
            #[cfg(windows)]
            let link = std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0;
            #[cfg(not(windows))]
            let link = m.is_symlink();
            if link {
                return Err(bad("links are not allowed"));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(io_error(e)),
    }
    Ok(path)
}
fn bounded_read(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = fs::File::open(path).map_err(io_error)?;
    let meta = file.metadata().map_err(io_error)?;
    if !meta.is_file() || meta.len() > max as u64 {
        return Err(bad("invalid file or byte budget exceeded"));
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > max {
        return Err(bad("file exceeds byte budget"));
    }
    Ok(bytes)
}

struct Session {
    program: Value,
    source: String,
    limits: Value,
    budget: Budget,
    metrics: bool,
}
impl Session {
    fn call(&self, dir: &Path, entry: &str, inputs: Value) -> Result<Value> {
        let mut req = compiler::request(
            self.program.clone(),
            entry,
            &inputs.to_string(),
            true,
            entry == "Fit",
        )
        .map_err(diagnostic)?;
        req["context"]["resource_root"] =
            json!(dir.to_str().ok_or_else(|| bad("expected UTF-8 path"))?);
        req["context"]["limits"] = self.limits.clone();
        req["context"]["benchmark_metrics"] = json!(self.metrics);
        let mut result = serde_json::to_value(host::run_request(&req, None)).map_err(bad)?;
        if result["ok"] != true {
            return Err((3, result));
        }
        let output = result["calculation_results"][format!("fn.Classifier::{entry}")].take();
        if output.is_null() {
            return Err(bad("expected Classifier module"));
        }
        Ok(json!({"value":output,"runtime":result["metadata"]["runtime_metrics"].take()}))
    }

    fn evaluate(&self, dir: &Path, d: &Dataset, classes: usize, test: bool) -> Result<Value> {
        let boundary = d.train + d.validation;
        let ids = if test {
            &d.ids[boundary..]
        } else {
            &d.ids[d.train..boundary]
        };
        let mut matrix = vec![vec![0usize; classes]; classes];
        let mut loss = 0.;
        let mut predictions = Vec::new();
        for chunk in ids.chunks((self.budget.inline / classes).clamp(1, 64)) {
            let rows = chunk
                .iter()
                .map(|&id| normalize(&d.rows[id], &d.mean, &d.scale))
                .collect::<Result<Vec<_>>>()?;
            let mut labels = vec![vec![0.; classes]; chunk.len()];
            for (row, &id) in labels.iter_mut().zip(chunk) {
                row[d.labels[id]] = 1.;
            }
            let result = self.call(dir, "Evaluate", json!({"rows":rows,"labels":labels}))?;
            let fields = &result["value"]["fields"];
            loss +=
                fields["loss"].as_f64().ok_or_else(|| bad("invalid loss"))? * chunk.len() as f64;
            let batch: Vec<usize> =
                serde_json::from_value(fields["predictions"].clone()).map_err(bad)?;
            if batch.len() != chunk.len() || batch.iter().any(|&p| p >= classes) {
                return Err(bad("invalid predictions"));
            }
            for (&id, &p) in chunk.iter().zip(&batch) {
                matrix[d.labels[id]][p] += 1;
            }
            predictions.extend(batch);
        }
        let mut report =
            self.call(dir, "Metrics", json!({"matrix":matrix}))?["value"]["fields"].take();
        report["loss"] = json!(loss / ids.len() as f64);
        report["confusion"] = json!(matrix);
        report["ids"] = json!(ids);
        report["predictions"] = json!(predictions);
        Ok(report)
    }

    fn predict(
        &self,
        dir: &Path,
        state: &state::State,
        input: &Value,
        assess: bool,
    ) -> Result<Value> {
        let rows: Vec<Vec<f64>> = serde_json::from_value(input["rows"].clone()).map_err(bad)?;
        if rows.is_empty() || (assess && rows.len() != 1) {
            return Err(bad("expected rows, or exactly one for Assess"));
        }
        let classes = state.spec.classes;
        self.budget.tensor(rows.len() * classes)?;
        let mut probabilities = Vec::new();
        for part in rows.chunks((self.budget.inline / classes).clamp(1, 64)) {
            let normalized = part
                .iter()
                .map(|x| normalize(x, &state.mean, &state.scale))
                .collect::<Result<Vec<_>>>()?;
            let batch: Vec<Vec<f64>> = serde_json::from_value(
                self.call(dir, "Predict", json!({"rows":normalized}))?["value"].take(),
            )
            .map_err(bad)?;
            if batch.len() != part.len() || batch.iter().any(|p| p.len() != classes) {
                return Err(bad("invalid prediction shape"));
            }
            probabilities.extend(batch);
        }
        let labels: Vec<_> = probabilities
            .iter()
            .map(|p| (1..classes).fold(0, |best, i| if p[i] > p[best] { i } else { best }))
            .collect();
        let mut result = json!({"predictions":labels,"probabilities":probabilities});
        if assess {
            let args = json!({"proposal":labels[0],"confidence":probabilities[0][labels[0]],"subject":input["subject"],"revision":input["revision"],"facts":input["facts"]});
            result["status"] = self.call(dir, "Assess", args)?["value"].take();
        }
        Ok(result)
    }
}

pub(super) fn run(opts: &Options, name: &str, source: &str, program: Value) -> Result<Value> {
    let entry = opts
        .entry
        .as_deref()
        .ok_or_else(|| usage("missing --entry"))?;
    let writing = matches!(entry, "Prepare" | "Fit");
    if !opts.read || (writing && !opts.write) {
        return Err(error(
            2,
            "CLI-PERM",
            "models require read permission and Prepare/Fit require write permission",
        ));
    }
    let root = Path::new(opts.root.as_deref().unwrap_or("."));
    let model = child(root, name)?;
    let limits = opts
        .limits
        .as_deref()
        .map(document)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    let resolved = host::resolve_limits(&limits).map_err(bad)?;
    let limit = |key: &str, max: usize| resolved[key].as_u64().map_or(max, |v| max.min(v as usize));
    let budget = Budget {
        file: limit("max_artifact_bytes", 64 << 20),
        bytes: limit("max_tensor_bytes", 128 << 20),
        elements: limit("max_elements", 10_000_000),
        inline: limit("inline_elements", 256),
    };
    let input: Value = serde_json::from_slice(&bounded_read(
        opts.inputs
            .as_deref()
            .ok_or_else(|| usage("missing --inputs"))?,
        limit("max_input_bytes", 8 << 20),
    )?)
    .map_err(bad)?;
    let session = Session {
        source: hash(source.as_bytes()),
        program,
        limits,
        budget,
        metrics: opts.metrics,
    };
    if !session.program["input_abi"]["entries"]["fn.Classifier::Model"].is_null() {
        let result = network::run(&session, root, &model, entry, input, &resolved)?;
        return Ok(json!({"ok":true,"entry":entry,"result":result}));
    }
    let result = match entry {
        "Prepare" | "Fit" => {
            let cfg: Train = serde_json::from_value(input).map_err(bad)?;
            let s = &cfg.spec;
            if !(2..=32).contains(&s.classes)
                || s.seed < 0
                || s.batch_size == 0
                || s.batch_size > 1_000_000
                || s.learning_rate <= 0.
                || !s.learning_rate.is_finite()
                || cfg.epochs == 0
                || cfg.epochs > 1_000_000
                || cfg.max_steps == Some(0)
            {
                return Err(bad("invalid training configuration"));
            }
            let d = Dataset::load(&child(root, &cfg.dataset)?, s, &session.budget)?;
            if !model.exists() {
                fs::create_dir(&model).map_err(io_error)?;
            }
            if entry == "Prepare" {
                state::publish(&model, "dataset.rstensor", &d.raw(&session.budget)?)?;
                json!({"dataset":d.digest,"mean":d.mean,"scale":d.scale,"train":d.train,"validation":d.validation,"test":d.ids.len()-d.train-d.validation,"ids":d.ids})
            } else {
                session.fit(&model, &cfg, &d)?
            }
        }
        "Predict" | "Assess" | "Evaluate" => {
            let (dir, state) = state::load(&model, &session)?;
            if entry == "Evaluate" {
                let file = child(
                    root,
                    input["dataset"]
                        .as_str()
                        .ok_or_else(|| bad("dataset required"))?,
                )?;
                let data = Dataset::load(&file, &state.spec, &session.budget)?;
                state.check(&data)?;
                let test = match input["partition"].as_str() {
                    Some("validation") => false,
                    Some("test") => true,
                    _ => return Err(bad("choose validation or test")),
                };
                session.evaluate(&dir, &data, state.spec.classes, test)?
            } else {
                session.predict(&dir, &state, &input, entry == "Assess")?
            }
        }
        _ => return Err(usage("unknown classifier entry")),
    };
    Ok(json!({"ok":true,"entry":entry,"result":result}))
}
