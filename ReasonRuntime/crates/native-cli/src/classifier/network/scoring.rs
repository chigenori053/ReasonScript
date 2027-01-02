use super::*;
fn rank(p: &[f64]) -> Vec<usize> {
    let mut ids: Vec<_> = (0..p.len()).collect();
    ids.sort_by(|&a, &b| p[b].total_cmp(&p[a]));
    ids
}
fn ratio(n: usize, d: usize) -> f64 {
    n as f64 / d.max(1) as f64
}

impl Network {
    fn batch(
        &self,
        params: &[Parameter],
        st: &State,
        rows: &[Vec<f64>],
        ids: &[usize],
    ) -> Result<Vec<f64>> {
        let mut x = Vec::new();
        for &i in ids {
            x.extend(normalize(&rows[i], &st.mean, &st.scale)?);
        }
        self.log_probs(params, x)
    }
    pub(super) fn score(
        &self,
        params: &[Parameter],
        st: &State,
        rows: &[Vec<f64>],
        labels: &[usize],
        ids: &[usize],
    ) -> Result<Value> {
        let n = self.classes();
        let mut matrix = vec![vec![0usize; n]; n];
        let mut loss = 0.;
        let mut predictions = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(128) {
            let values = self.batch(params, st, rows, chunk)?;
            for (&id, p) in chunk.iter().zip(values.chunks_exact(n)) {
                let prediction = rank(p)[0];
                matrix[labels[id]][prediction] += 1;
                predictions.push(prediction);
                loss -= p[labels[id]];
            }
        }
        if !loss.is_finite() || ids.is_empty() {
            return Err(bad("invalid evaluation"));
        }
        let (mut precision, mut recall, mut f1) = (vec![], vec![], vec![]);
        let mut correct = 0;
        for i in 0..n {
            let obs = matrix[i].iter().sum();
            let guesses = matrix.iter().map(|row| row[i]).sum();
            let tp = matrix[i][i];
            correct += tp;
            precision.push(ratio(tp, guesses));
            recall.push(ratio(tp, obs));
            f1.push(ratio(2 * tp, obs + guesses));
        }
        Ok(
            json!({"loss":loss/ids.len() as f64,"accuracy":ratio(correct,ids.len()),"macro_f1":f1.iter().sum::<f64>()/n as f64,"precision":precision,"recall":recall,"f1":f1,"confusion":matrix,"predictions":predictions,"ids":ids}),
        )
    }
    pub(super) fn predict(
        &self,
        s: &Session,
        root: &Path,
        params: &[Parameter],
        st: &State,
        input: Value,
        assess: bool,
    ) -> Result<Value> {
        let rows: Vec<Vec<f64>> = serde_json::from_value(input["rows"].clone()).map_err(bad)?;
        let n = self.classes();
        let k = match input.get("k") {
            Some(v) => v.as_u64().unwrap_or(0) as usize,
            None => n.min(3),
        };
        if rows.is_empty() || (assess && rows.len() != 1) || k == 0 || k > n {
            return Err(bad("invalid rows or k"));
        }
        s.budget.tensor(rows.len() * n)?;
        let mut results = vec![];
        for chunk in (0..rows.len()).collect::<Vec<_>>().chunks(128) {
            let values = self.batch(params, st, &rows, chunk)?;
            for log in values.chunks_exact(n) {
                let p: Vec<_> = log.iter().map(|x| x.exp()).collect();
                let order = rank(&p);
                let entropy = -p.iter().zip(log).map(|(a, b)| a * b).sum::<f64>();
                let margin = p[order[0]] - p[order[1]];
                let mut report = json!({"probabilities":p,"label":order[0],"top_k":&order[..k],"margin":margin,"entropy":entropy});
                if assess {
                    let args = json!({"proposal":order[0],"confidence":p[order[0]],"margin":margin,"entropy":entropy,
                        "subject":input["subject"],"revision":input["revision"],"facts":input["facts"]});
                    report["status"] = s.call(root, "Assess", args)?["value"].take();
                }
                results.push(report);
            }
        }
        Ok(json!({"predictions":results}))
    }
}
