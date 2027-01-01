//! Keep one relative edit sequence per mutation. Only the VM's identity
//! index can supply the paths, so equal edits from different writes never
//! merge. Expansion visits paths first, then edits in their original order.
use super::shared::{Projection, Views};
use super::{diff, json, pointer, Json, Path, TraceState};
use super::{ExecutionControl, RuntimeError};
use std::sync::{Arc, Weak};

// Schema 3 numbers the first four eligible explicit lists in event order.
// Store offsets into the charged pending groups, never a second path copy.
// Weak identity accelerates hits but exact paths decide after eviction/resume.
const MAX_LISTS: usize = 4;
const MAX_PATHS: usize = 2048;

#[derive(Default)]
pub(crate) struct Dictionary(Vec<(usize, Weak<Projection>)>);

impl Dictionary {
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn restore(
        groups: &[Json],
        control: &ExecutionControl,
    ) -> Result<Self, RuntimeError> {
        let mut result = Self::default();
        for (i, group) in groups.iter().enumerate() {
            control.check()?;
            let Some(paths) = group.get("paths") else {
                continue;
            };
            match paths {
                Json::Array(list) if list.len() >= 2 => {
                    if list.len() <= MAX_PATHS && result.0.len() < MAX_LISTS {
                        result.0.push((i, Weak::new()));
                    }
                }
                _ if paths.as_u64().is_some_and(|id| id < result.0.len() as u64) => {}
                _ => {
                    return Err(RuntimeError::new(
                        "RT-CHECKPOINT-001",
                        "invalid pending path reference",
                    ))
                }
            }
        }
        Ok(result)
    }

    fn encode(
        &mut self,
        groups: &[Json],
        projection: Option<&Arc<Projection>>,
        paths: &[String],
    ) -> Json {
        if let Some(p) = projection {
            if let Some(id) = self
                .0
                .iter()
                .position(|(_, prior)| prior.as_ptr() == Arc::as_ptr(p))
            {
                return json!(id);
            }
        }
        let weak = projection.map(Arc::downgrade).unwrap_or_default();
        if paths.len() <= MAX_PATHS {
            for (id, (offset, prior)) in self.0.iter_mut().enumerate() {
                let stored = groups[*offset]["paths"].as_array().unwrap();
                if stored.len() == paths.len() && stored.iter().zip(paths).all(|(a, b)| a == b) {
                    *prior = weak;
                    return json!(id);
                }
            }
            if self.0.len() < MAX_LISTS {
                self.0.push((groups.len(), weak));
            }
        }
        Json::Array(paths.iter().cloned().map(Json::String).collect())
    }
}

#[derive(Default)]
pub(super) struct Edits {
    expanded: Vec<(Path, Vec<Json>)>,
    paths: Vec<Path>,
    projected: Option<Arc<Projection>>,
    multiple_targets: bool,
    relative: Vec<Json>,
}

impl Edits {
    pub(super) fn for_targets(count: usize) -> Self {
        Self {
            multiple_targets: count > 1,
            ..Self::default()
        }
    }

    pub(super) fn record_views(
        &mut self,
        shared: bool,
        views: Views,
        relative: &[String],
        old: Option<&Json>,
        new: &Json,
    ) {
        // Multiple physical targets still need one globally ordered list.
        match views {
            Views::Cached(p) if !self.multiple_targets => {
                diff(old, Some(new), relative, &mut self.relative);
                self.projected = Some(p);
            }
            Views::Cached(p) => {
                for view in &p.views {
                    let mut wire = view.wire.clone();
                    wire.extend_from_slice(relative);
                    self.record(shared, wire, old, new);
                }
            }
            Views::Owned(views) => {
                for mut view in views {
                    view.wire.extend_from_slice(relative);
                    self.record(shared, view.wire, old, new);
                }
            }
        }
    }

    pub(super) fn record(&mut self, shared: bool, path: Path, old: Option<&Json>, new: &Json) {
        if shared {
            // Each physical projection belongs to the same owner and suffix.
            if self.paths.is_empty() {
                diff(old, Some(new), &[], &mut self.relative);
            }
            self.paths.push(path);
        } else {
            let mut group = Vec::new();
            diff(old, Some(new), &path, &mut group);
            self.expanded.push((path, group));
        }
    }

    pub(super) fn emit(mut self, state: &mut TraceState) {
        if !self.relative.is_empty() {
            if let Some(p) = self.projected {
                state.append_projected(&p, self.relative);
                return;
            }
            #[cfg(test)]
            if self.paths.len() > 1 {
                super::PATH_SORTS.with(|n| n.set(n.get() + 1));
            }
            self.paths.sort();
            let paths = self.paths.iter().map(|p| pointer(p)).collect();
            state.append_group(paths, self.relative);
        }
        #[cfg(test)]
        if self.expanded.len() > 1 {
            super::PATH_SORTS.with(|n| n.set(n.get() + 1));
        }
        self.expanded.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, mut group) in self.expanded {
            state.changes.append(&mut group);
        }
    }
}

impl TraceState {
    pub(super) fn append_projected(&mut self, p: &Arc<Projection>, edits: Vec<Json>) {
        if !self.shared_changes {
            for prefix in &p.pointers {
                for edit in &edits {
                    let mut absolute = edit.clone();
                    let suffix = edit["path"].as_str().unwrap();
                    absolute["path"] = Json::String(format!("{prefix}{suffix}"));
                    self.changes.push(absolute);
                }
            }
        } else if self.dictionary.is_some() {
            self.append_indexed(Some(p), &p.pointers, edits);
        } else if self.last_paths.is_some() && self.last_projection.as_ptr() == Arc::as_ptr(p) {
            let mut group = json!({"paths":"previous"});
            group["edits"] = Json::Array(edits);
            self.changes.push(group);
        } else {
            self.append_group(p.pointers.clone(), edits);
            self.last_projection = Arc::downgrade(p);
        }
    }

    fn append_indexed(
        &mut self,
        projection: Option<&Arc<Projection>>,
        paths: &[String],
        edits: Vec<Json>,
    ) {
        let paths = self
            .dictionary
            .as_mut()
            .unwrap()
            .encode(&self.changes, projection, paths);
        if paths.is_array() {
            self.last_paths = Some(self.changes.len());
        }
        let mut group = json!({});
        group["paths"] = paths;
        group["edits"] = Json::Array(edits);
        self.changes.push(group);
    }

    pub(super) fn append_group(&mut self, paths: Vec<String>, mut edits: Vec<Json>) {
        if paths.len() == 1 {
            for edit in &mut edits {
                let suffix = edit["path"].as_str().unwrap();
                edit["path"] = Json::String(format!("{}{suffix}", paths[0]));
            }
            self.changes.append(&mut edits);
        } else if self.dictionary.is_some() {
            self.append_indexed(None, &paths, edits);
        } else {
            // This cursor is event-local and points directly to the last
            // explicit path list, including after a pause mid-mutation sequence.
            let paths = Json::Array(paths.into_iter().map(Json::String).collect());
            let mut group = json!({});
            if self
                .last_paths
                .is_some_and(|i| self.changes[i]["paths"] == paths)
            {
                group["paths"] = json!("previous");
            } else {
                self.last_projection = Default::default();
                self.last_paths = Some(self.changes.len());
                group["paths"] = paths;
            }
            group["edits"] = Json::Array(edits);
            self.changes.push(group);
        }
    }
}

// The compact tuple drops the four field names. Compare against the exact
// expanded UTF-8 size without allocating a changes array for every alias.
fn tuple(mut edit: Json) -> Json {
    Json::Array(
        ["operation", "path", "old", "new"]
            .map(|k| edit[k].take())
            .into(),
    )
}

pub(super) fn adaptive(event: &mut Json, mut groups: Vec<Json>, grouped: bool) {
    use super::encoded;
    // A nonempty tuple sequence always saves more field names than the
    // "compact_" prefix costs. No alias table can help ungrouped edits.
    if !grouped {
        event["compact_changes"] = Json::Array(groups.into_iter().map(tuple).collect());
        return;
    }
    // '[' and ']' minus one trailing comma.
    let mut expanded = 1u128;
    let mut count = 0u128;
    let mut prefixes = 0u128;
    for group in &mut groups {
        if group.get("paths").is_none() {
            *group = tuple(group.take());
            expanded += encoded(group) as u128 + 1;
            continue;
        }
        let mut paths = group["paths"].take();
        if let Some(items) = paths.as_array() {
            count = items.len() as u128;
            prefixes = items.iter().map(|p| (encoded(p) - 2) as u128).sum();
        } else {
            paths = Json::Null;
        }
        let mut edits = group["edits"].take();
        for edit in edits.as_array_mut().unwrap() {
            *edit = tuple(edit.take());
            expanded += count * (encoded(edit) as u128 + 1) + prefixes;
        }
        *group = Json::Array(vec![paths, edits]);
    }
    let mut compact = json!({"schema":"reasonscript-state-changes/2.0"});
    compact["groups"] = Json::Array(groups);
    // Include field names, with ties favoring simpler absolute paths.
    if encoded(&compact) as u128 + ("shared_changes".len() as u128)
        < expanded + "compact_changes".len() as u128
    {
        event["shared_changes"] = compact;
        return;
    }
    let mut changes = Vec::new();
    let mut previous = Vec::new();
    for group in compact["groups"].as_array_mut().unwrap() {
        if group.as_array().unwrap().len() == 4 {
            changes.push(group.take());
        } else {
            if let Json::Array(paths) = group[0].take() {
                previous = paths;
            }
            for path in &previous {
                for edit in group[1].as_array().unwrap() {
                    let mut absolute = edit.clone();
                    absolute[1] = Json::String(format!(
                        "{}{}",
                        path.as_str().unwrap(),
                        edit[1].as_str().unwrap()
                    ));
                    changes.push(absolute);
                }
            }
        }
    }
    event["compact_changes"] = Json::Array(changes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::ExecutionControl;

    #[test]
    fn pending_dictionary_rejects_forward_references() {
        let control = ExecutionControl::default();
        let first = json!({"paths":["/a","/b"]});
        for invalid in [json!(1), json!(-1), json!(false), json!("previous")] {
            assert!(
                Dictionary::restore(&[first.clone(), json!({"paths":invalid})], &control).is_err()
            );
        }
        assert!(Dictionary::restore(&[first, json!({"paths":0})], &control).is_ok());
    }

    #[test]
    fn relative_edits_and_previous_paths_survive_mid_event_resume() {
        let mut state = TraceState {
            shared_changes: true,
            ..Default::default()
        };
        state.begin("loop", 1);
        let mut edits = Edits::default();
        for name in ["z", "a/~"] {
            edits.record(true, vec![name.into()], Some(&json!([1, 2])), &json!([3]));
        }
        assert_eq!(edits.relative.len(), 2);
        state.emit_edits(edits);
        assert_eq!(state.changes.len(), 1);
        assert_eq!(state.changes[0]["paths"], json!(["/a~1~0", "/z"]));
        let data = serde_json::to_vec(&state).unwrap();
        let mut saved: TraceState = serde_json::from_slice(&data).unwrap();
        let mut fresh = TraceState {
            shared_changes: true,
            ..Default::default()
        };
        saved
            .restore_aliases(&mut fresh, true, &ExecutionControl::default())
            .unwrap();
        let mut next = Edits::default();
        for name in ["a/~", "z"] {
            next.record(true, vec![name.into()], Some(&json!(3)), &json!(4));
        }
        saved.emit_edits(next);
        let event = saved.end("loop").unwrap();
        assert_eq!(event["shared_changes"]["groups"][1]["paths"], "previous");
        assert!(saved.last_paths.is_none());
        assert_eq!(saved.managed_bytes(), saved.scan_managed_bytes());
    }
}
