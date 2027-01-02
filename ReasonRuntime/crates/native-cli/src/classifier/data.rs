//! Numeric matrices with row identity defined by the original zero-based row index.
use super::*;
use reasonscript_tensor_core::{io as tensor_io, rng, Dtype, TensorData};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonRows {
    features: Vec<Vec<f64>>,
    labels: Vec<usize>,
}

pub struct Dataset {
    pub rows: Vec<Vec<f64>>,
    pub labels: Vec<usize>,
    pub ids: Vec<usize>,
    pub train: usize,
    pub validation: usize,
    pub digest: String,
    pub mean: Vec<f64>,
    pub scale: Vec<f64>,
}

pub(super) fn permutation(n: usize, seed: i64, stream: i64) -> Result<Vec<usize>> {
    Ok(rng::permutation(n as i64, seed, stream)
        .map_err(|e| bad(e.message))?
        .into_iter()
        .map(|x| x as usize)
        .collect())
}

fn parse(path: &Path, bytes: &[u8]) -> Result<JsonRows> {
    let mut features = vec![];
    let mut labels = vec![];
    let mut push = |row: &[f64]| -> Result<()> {
        let (label, x) = row.split_last().ok_or_else(|| bad("empty record"))?;
        if !label.is_finite() || *label < 0.0 || label.fract() != 0.0 {
            return Err(bad("expected integer class"));
        }
        features.push(x.to_vec());
        labels.push(*label as usize);
        Ok(())
    };
    match path.extension().and_then(|s| s.to_str()) {
        Some("json") => return serde_json::from_slice(bytes).map_err(bad),
        Some("csv") => {
            for line in std::str::from_utf8(bytes).map_err(bad)?.lines() {
                let row = line
                    .split(',')
                    .map(|v| v.trim().parse::<f64>())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(bad)?;
                push(&row)?;
            }
        }
        Some("rstensor") => {
            let t = tensor_io::decode(bytes).map_err(|e| bad(e.message))?;
            let [n, w] = t.shape.as_slice() else {
                return Err(bad("expected rank 2 dataset"));
            };
            if *w < 2 || n.checked_mul(*w) != Some(t.data.len()) {
                return Err(bad("invalid dataset dimensions"));
            }
            for row in t.data.chunks_exact(*w) {
                push(row)?;
            }
        }
        _ => return Err(bad("dataset extension must be csv, json or rstensor")),
    }
    Ok(JsonRows { features, labels })
}

pub fn encode(shape: Vec<usize>, data: Vec<f64>, budget: &Budget) -> Result<Vec<u8>> {
    budget.tensor(data.len())?;
    let bytes = tensor_io::encode(&TensorData {
        shape,
        dtype: Dtype::F64,
        data,
    })
    .0;
    if bytes.len() > budget.file {
        return Err(bad("artifact too large"));
    }
    Ok(bytes)
}

impl Dataset {
    pub fn load(path: &Path, spec: &Spec, budget: &Budget) -> Result<Self> {
        Self::split(path, spec, budget, false)
    }
    pub(super) fn split(
        path: &Path,
        spec: &Spec,
        budget: &Budget,
        external_test: bool,
    ) -> Result<Self> {
        let (rows, labels, digest) = external(path, budget, spec.classes)?;
        let n = rows.len();
        let width = rows[0].len();
        let [a, b, c] = spec.split;
        if a == 0 || b == 0 || (c == 0 && !external_test) || a as u64 + b as u64 + c as u64 != 100 {
            return Err(bad(
                "split requires three positive percentages totaling 100",
            ));
        }
        let train = n * a as usize / 100;
        let validation = if c == 0 {
            n - train
        } else {
            n * b as usize / 100
        };
        if train == 0 || validation == 0 || (c != 0 && train + validation >= n) {
            return Err(bad("empty partition"));
        }
        let ids = permutation(n, spec.seed, 0)?;
        // Welford population variance, fitted solely on the training partition.
        let mut mean = vec![0.0; width];
        let mut scale = vec![0.0; width];
        for (i, &id) in ids[..train].iter().enumerate() {
            for (k, &v) in rows[id].iter().enumerate() {
                let delta = v - mean[k];
                mean[k] += delta / (i + 1) as f64;
                scale[k] += delta * (v - mean[k]);
            }
        }
        for v in &mut scale {
            *v = (*v / train as f64).sqrt();
            if *v == 0.0 {
                *v = 1.0;
            }
        }
        if mean.iter().chain(&scale).any(|x| !x.is_finite()) {
            return Err(bad("invalid normalization"));
        }
        Ok(Self {
            rows,
            labels,
            ids,
            train,
            validation,
            digest,
            mean,
            scale,
        })
    }

    pub fn raw(&self, budget: &Budget) -> Result<Vec<u8>> {
        let data = self
            .rows
            .iter()
            .zip(&self.labels)
            .flat_map(|(r, y)| r.iter().copied().chain([*y as f64]))
            .collect();
        encode(vec![self.rows.len(), self.mean.len() + 1], data, budget)
    }
    pub fn write_training(&self, dir: &Path, spec: &Spec, budget: &Budget) -> Result<()> {
        let t = &self.ids[..self.train];
        let mut x = Vec::with_capacity(self.train * self.mean.len());
        budget.tensor(self.train * spec.classes)?;
        let mut y = vec![0.; self.train * spec.classes];
        let order = if spec.shuffle_labels {
            permutation(self.train, spec.seed, 1)?
        } else {
            (0..self.train).collect()
        };
        for (i, &id) in t.iter().enumerate() {
            x.extend(normalize(&self.rows[id], &self.mean, &self.scale)?);
            y[i * spec.classes + self.labels[t[order[i]]]] = 1.;
        }
        for (name, width, values) in [
            ("features", self.mean.len(), x),
            ("labels", spec.classes, y),
        ] {
            fs::write(
                dir.join(format!("{name}.rstensor")),
                encode(vec![t.len(), width], values, budget)?,
            )
            .map_err(io_error)?;
        }
        Ok(())
    }
}

pub fn normalize(row: &[f64], mean: &[f64], scale: &[f64]) -> Result<Vec<f64>> {
    if row.len() != mean.len() || mean.len() != scale.len() {
        return Err(bad("feature width mismatch"));
    }
    row.iter()
        .zip(mean)
        .zip(scale)
        .map(|((&v, &m), &s)| {
            let x = (v - m) / s;
            if x.is_finite() {
                Ok(x)
            } else {
                Err(bad("non-finite normalized value"))
            }
        })
        .collect()
}

pub(super) fn external(
    path: &Path,
    budget: &Budget,
    classes: usize,
) -> Result<(Vec<Vec<f64>>, Vec<usize>, String)> {
    let JsonRows {
        features: rows,
        labels,
    } = parse(path, &bounded_read(path, budget.file)?)?;
    let n = rows.len();
    let width = rows.first().map_or(0, Vec::len);
    if n != labels.len()
        || !(3..=1_000_000).contains(&n)
        || !(1..=1024).contains(&width)
        || labels.iter().any(|&y| y >= classes)
        || rows
            .iter()
            .any(|x| x.len() != width || x.iter().any(|v| !v.is_finite()))
    {
        return Err(bad("invalid dataset shape, label or non-finite feature"));
    }
    budget.tensor(n * (width + 1))?;
    let mut hash = Sha256::new();
    hash.update((width as u64).to_le_bytes());
    for (x, y) in rows.iter().zip(&labels) {
        for f in x {
            hash.update(f.to_le_bytes());
        }
        hash.update((*y as u64).to_le_bytes());
    }
    Ok((rows, labels, format!("{:x}", hash.finalize())))
}
