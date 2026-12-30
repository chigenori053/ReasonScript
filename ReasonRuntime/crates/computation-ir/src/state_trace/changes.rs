//! Keep one relative edit sequence per mutation. Only the VM's identity
//! index can supply the paths, so equal edits from different writes never
//! merge. Expansion visits paths first, then edits in their original order.
use super::{diff, json, pointer, Json, Path, TraceState};

#[derive(Default)]
pub(super) struct Edits {
    expanded: Vec<(Path, Vec<Json>)>,
    paths: Vec<Path>,
    relative: Vec<Json>,
}

impl Edits {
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
            self.paths.sort();
            let paths = self.paths.iter().map(|p| pointer(p)).collect();
            state.append_group(paths, self.relative);
        }
        self.expanded.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, mut group) in self.expanded {
            state.changes.append(&mut group);
        }
    }
}

impl TraceState {
    pub(super) fn append_group(&mut self, paths: Vec<String>, mut edits: Vec<Json>) {
        if paths.len() == 1 {
            for edit in &mut edits {
                let suffix = edit["path"].as_str().unwrap();
                edit["path"] = Json::String(format!("{}{suffix}", paths[0]));
            }
            self.changes.append(&mut edits);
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
                self.last_paths = Some(self.changes.len());
                group["paths"] = paths;
            }
            group["edits"] = Json::Array(edits);
            self.changes.push(group);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::ExecutionControl;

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
