//! Self-contained snapshots for trace readers. IDs are assigned in order
//! of discovery from visible paths, independent of VM addresses, prior
//! allocations, slot vacancies and frame reconstruction order.
use super::{shared::public, ExecutionControl, Json, Path, RuntimeError, TraceState};
use serde_json::json;
use std::collections::HashMap;

impl TraceState {
    pub(crate) fn attach_checkpoint(
        &self,
        event: &mut Json,
        shared: bool,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        if shared {
            event["shared_checkpoint"] = self.shared_checkpoint(control)?;
        } else {
            event["checkpoint"] = self.checkpoint();
        }
        Ok(())
    }

    fn shared_checkpoint(&self, control: &ExecutionControl) -> Result<Json, RuntimeError> {
        let mut ids = HashMap::new();
        let mut queue = Vec::new();
        let mut links = Vec::new();
        let mut bodies = Vec::new();
        let mut bindings = serde_json::Map::new();
        for (name, value) in &self.state {
            control.check()?;
            bindings.insert(public(name).to_owned(), value.clone());
        }
        // Owner zero denotes the binding table. All other owners are
        // one-based collection numbers. The link table distinguishes a
        // reference placeholder from a literal null at any other path.
        let mut owner = 0;
        loop {
            control.check()?;
            let mut edges: Vec<(Path, &String)> = Vec::new();
            if owner == 0 {
                for (path, target) in &self.store.links {
                    control.check()?;
                    if !self.store.data.contains_key(&path[0]) {
                        let mut path = path.clone();
                        path[0] = public(&path[0]).to_owned();
                        edges.push((path, target));
                    }
                }
            } else {
                let root: &String = queue[owner - 1];
                let path = vec![root.clone()];
                let rows = self.store.data[root].as_array().expect("native collection");
                let slots = self.sparse.get(&path);
                let mut body = Vec::with_capacity(slots.map_or(rows.len(), |s| s.live));
                for (i, row) in rows.iter().enumerate() {
                    control.check()?;
                    if slots.is_none_or(|s| s.contains(i)) {
                        body.push(row.clone());
                    }
                }
                bodies.push(Json::Array(body));
                for (child, target) in self
                    .store
                    .links
                    .range(path.clone()..)
                    .take_while(|(p, _)| p.starts_with(&path))
                {
                    control.check()?;
                    edges.push((self.wire_path(child)[1..].to_vec(), target));
                }
            }
            edges.sort_by(|a, b| a.0.cmp(&b.0));
            for (path, target) in edges {
                let id = *ids.entry(target).or_insert_with(|| {
                    queue.push(target);
                    queue.len()
                });
                links.push(json!({"owner":owner,"path":path,"target":id}));
            }
            if owner == queue.len() {
                break;
            }
            owner += 1;
        }
        debug_assert_eq!(bodies.len(), self.store.data.len());
        let mut snapshot = json!({"schema":"reasonscript-state-checkpoint/1.0"});
        snapshot["bindings"] = Json::Object(bindings);
        snapshot["collections"] = Json::Array(bodies);
        snapshot["links"] = Json::Array(links);
        Ok(snapshot)
    }
}
