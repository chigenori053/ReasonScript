//! A bounded journal against the last durable, dense row numbering.
//! Native collections only append. Added rows therefore always form a suffix,
//! even after removals, sparse compaction and updates through aliases.
use super::{encoded, json, ExecutionControl, Json, Path, RuntimeError, Slots, TraceState};
use std::collections::BTreeSet;

const MAX_EDITS: usize = 128;

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Journal {
    source: usize,
    length: usize,
    removed: BTreeSet<usize>,
    changed: BTreeSet<usize>,
}

impl Journal {
    pub(super) fn new(source: usize, length: usize) -> Self {
        Self {
            source,
            length,
            removed: BTreeSet::new(),
            changed: BTreeSet::new(),
        }
    }

    fn edits(&self) -> usize {
        self.removed.len() + self.changed.len()
    }

    pub(super) fn bytes(&self) -> u64 {
        96 + 16 * self.edits() as u64
    }

    fn mark(&mut self, mut index: usize, remove: bool) {
        for &gap in &self.removed {
            if gap > index {
                break;
            }
            index += 1;
        }
        if index < self.length {
            if remove {
                self.changed.remove(&index);
                self.removed.insert(index);
            } else {
                self.changed.insert(index);
            }
        }
    }

    pub(super) fn patch(
        &self,
        rows: &[Json],
        slots: Option<&Slots>,
        control: &ExecutionControl,
    ) -> Result<Option<Json>, RuntimeError> {
        let live = slots.map_or(rows.len(), |s| s.live);
        let kept = self.length - self.removed.len();
        if live == self.length && self.edits() == 0 {
            return Ok(Some(json!({"reuse": self.source})));
        }
        // A full body costs less when all original rows have been replaced.
        if self.changed.len() == kept {
            return Ok(None);
        }
        let row = |i| &rows[slots.map_or(i, |s| s.select(i))];
        let mut replace = Vec::new();
        let mut gaps = self.removed.iter().peekable();
        let mut offset = 0;
        for &index in &self.changed {
            control.check()?;
            while gaps.next_if(|&&gap| gap < index).is_some() {
                offset += 1;
            }
            replace.push((index, row(index - offset)));
        }
        // Appended values occur in both encodings. Compare the two
        // prefixes before copying any of the suffix. The full array has
        // one extra separator when it has a nonempty prefix and suffix.
        let mut patch = json!({"patch":self.source, "length":self.length, "remove":self.removed,
                            "replace":replace, "append":[]});
        let cost = encoded(&patch);
        let mut size = 1 + u64::from(kept < live);
        if cost >= size + 2 * kept as u64 {
            for i in 0..kept {
                control.check()?;
                size += 1 + encoded(row(i));
                if size > cost {
                    break;
                }
            }
            if size <= cost {
                return Ok(None);
            }
        }
        let append = patch["append"].as_array_mut().unwrap();
        for i in kept..live {
            control.check()?;
            append.push(row(i).clone());
        }
        Ok(Some(patch))
    }
}

impl TraceState {
    pub(super) fn mark_row(&mut self, root: &str, index: usize, remove: bool) {
        if let Some(journal) = self.journals.get_mut(root) {
            self.journal_bytes -= journal.bytes();
            journal.mark(index, remove);
            if journal.edits() > MAX_EDITS {
                self.journals.remove(root);
            } else {
                self.journal_bytes += journal.bytes();
            }
        }
    }

    // Store local roots are allocated in binding discovery order, which can
    // change across resume. Number them by ordered links from restored locals.
    // The VM value graph preserves physical slots, including vacancies.
    fn ordered_roots(&self, control: &ExecutionControl) -> Result<Vec<String>, RuntimeError> {
        let mut seen = BTreeSet::new();
        let mut roots = Vec::new();
        for (path, root) in &self.store.links {
            control.check()?;
            if !self.store.data.contains_key(&path[0]) && seen.insert(root) {
                roots.push(root.clone());
            }
        }
        let mut i = 0;
        while i < roots.len() {
            let prefix: Path = vec![roots[i].clone()];
            for (_, child) in self
                .store
                .links
                .range(prefix.clone()..)
                .take_while(|(path, _)| path.starts_with(&prefix))
            {
                control.check()?;
                if seen.insert(child) {
                    roots.push(child.clone());
                }
            }
            i += 1;
        }
        Ok(roots)
    }

    pub(super) fn save_journals(&mut self, control: &ExecutionControl) -> Result<(), RuntimeError> {
        if self.journals.is_empty() {
            return Ok(());
        }
        let mut current = std::mem::take(&mut self.journals);
        for (i, root) in self.ordered_roots(control)?.into_iter().enumerate() {
            if let Some(j) = current.remove(&root) {
                self.journals.insert(i.to_string(), j);
            }
        }
        debug_assert!(current.is_empty());
        Ok(())
    }

    pub(super) fn restore_journals(
        &mut self,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        if self.journals.is_empty() {
            return Ok(());
        }
        let mut saved = std::mem::take(&mut self.journals);
        let mut sources = BTreeSet::new();
        let bad = || RuntimeError::new("RT-CHECKPOINT-001", "invalid trace row journal");
        for (i, root) in self.ordered_roots(control)?.into_iter().enumerate() {
            if let Some(j) = saved.remove(&i.to_string()) {
                let rows = self.store.data[&root].as_array().unwrap();
                let live = self
                    .sparse
                    .get(&[root.clone()][..])
                    .map_or(rows.len(), |s| s.live);
                if self.base.as_ref().is_none_or(|b| j.source > b.row_sources)
                    || j.source == 0
                    || !sources.insert(j.source)
                    || j.edits() > MAX_EDITS
                    || !j.removed.is_disjoint(&j.changed)
                    || j.removed.iter().chain(&j.changed).any(|&n| n >= j.length)
                    || j.length - j.removed.len() > live
                {
                    return Err(bad());
                }
                self.journal_bytes += j.bytes();
                self.journals.insert(root, j);
            }
        }
        if !saved.is_empty() {
            return Err(bad());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_indices_survive_interleaved_deletes_and_replacements() {
        let mut j = Journal::new(1, 100);
        for i in [9, 2, 3, 5] {
            j.mark(i, true);
        }
        j.mark(6, false);
        j.mark(0, false);
        j.mark(96, false); // appended
        let rows = (0..97).map(|i| json!(i)).collect::<Vec<_>>();
        let patch = j
            .patch(&rows, None, &ExecutionControl::default())
            .unwrap()
            .unwrap();
        assert_eq!(patch["remove"], json!([2, 4, 7, 9]));
        assert_eq!(patch["replace"], json!([[0, 0], [10, 6]]));
        assert_eq!(patch["append"], json!([96]));
    }
}
