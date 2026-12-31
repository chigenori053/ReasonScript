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
