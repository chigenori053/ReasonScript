//! Shared and incremental snapshots for trace readers. IDs are assigned in order
//! of discovery from visible paths, independent of VM addresses, prior
//! allocations, slot vacancies and frame reconstruction order.
use super::rows::Journal;
use super::{
    shared::public, Digest, ExecutionControl, Json, Path, RuntimeError, Sha256, TraceConfig,
    TraceMode, TraceState,
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

// Incremental mode stores fingerprints. Row mode retains source numbers. VM addresses and physical slots change on resume.
// A cold cache recomputes the same fingerprints from restored dense rows.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Base {
    event: u64,
    depth: u8,
    hashes: Vec<[u8; 32]>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) row_sources: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

impl TraceMode {
    pub(crate) fn permanent(self, id: u64) -> bool {
        self != Self::Sampled || id <= 100 || id % 100 == 0
    }
}

impl TraceState {
    pub(super) fn valid_base(&self) -> bool {
        self.base
            .as_ref()
            .is_none_or(|b| b.event > 0 && Some(b.event) <= self.previous_event_id && b.depth < 32)
    }

    pub(super) fn base_bytes(&self) -> u64 {
        // Header, then digest and reserved lookup slot (17-byte root + index).
        self.base
            .as_ref()
            .map_or(0, |b| 24 + 64 * b.hashes.len() as u64)
    }

    pub(crate) fn attach_checkpoint(
        &mut self,
        event: &mut Json,
        frame_depth: usize,
        config: &TraceConfig,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        if config.shared_checkpoints {
            event["shared_checkpoint"] = self.shared_checkpoint(
                config,
                frame_depth,
                event["event_id"].as_u64().unwrap_or(0),
                control,
            )?;
        } else {
            event["checkpoint"] = self.checkpoint();
        }
        Ok(())
    }

    fn shared_checkpoint(
        &mut self,
        config: &TraceConfig,
        frame_depth: usize,
        event: u64,
        control: &ExecutionControl,
    ) -> Result<Json, RuntimeError> {
        control.check()?;
        let incremental = config.incremental_checkpoints;
        // An evictable sample must never become a dependency.
        let durable = incremental && config.mode.permanent(event);
        let base = self.base.as_ref().filter(|b| b.depth < 31);
        let mut previous = HashMap::new();
        if let Some(b) = base {
            for (i, hash) in b.hashes.iter().enumerate() {
                control.check()?;
                previous.entry(*hash).or_insert(i + 1);
            }
        }
        let mut hashes = Vec::new();
        let mut clean = HashMap::new();
        let mut journals = BTreeMap::new();
        let mut reused = false;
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
                let mut reference = None;
                if config.row_checkpoints {
                    if durable {
                        journals.insert(
                            root.clone(),
                            Journal::new(owner, slots.map_or(rows.len(), |s| s.live)),
                        );
                    }
                    if base.is_some() {
                        if let Some(journal) = self.journals.get(root) {
                            reference = journal.patch(rows, slots, control)?;
                        }
                    }
                } else if incremental {
                    let hash = if let Some(index) = self.store.clean.get(root) {
                        self.base.as_ref().unwrap().hashes[*index]
                    } else {
                        // Stream NUL-delimited JSON rows into the digest.
                        // Links are always rewritten, even if placeholders match.
                        let mut digest = Sha256::new();
                        for (i, row) in rows.iter().enumerate() {
                            control.check()?;
                            if slots.is_none_or(|s| s.contains(i)) {
                                serde_json::to_writer(&mut digest, row).expect("JSON row");
                                digest.update([0]);
                            }
                        }
                        digest.finalize().into()
                    };
                    reference = previous.get(&hash).map(|index| json!({"reuse":index}));
                    if durable {
                        clean.insert(root.clone(), hashes.len());
                        hashes.push(hash);
                    }
                }
                if let Some(body) = reference {
                    reused = true;
                    bodies.push(body);
                } else {
                    let mut body = Vec::with_capacity(slots.map_or(rows.len(), |s| s.live));
                    for (i, row) in rows.iter().enumerate() {
                        control.check()?;
                        if slots.is_none_or(|s| s.contains(i)) {
                            body.push(row.clone());
                        }
                    }
                    bodies.push(Json::Array(body));
                }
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
        if incremental {
            snapshot["schema"] = if config.row_checkpoints {
                json!("reasonscript-state-checkpoint/3.0")
            } else {
                json!("reasonscript-state-checkpoint/2.0")
            };
            snapshot["frame_depth"] = json!(frame_depth);
            snapshot["durable"] = json!(durable);
            let mut depth = 0;
            if reused {
                let b = base.expect("reuse requires a base");
                snapshot["base_event_id"] = json!(b.event);
                depth = b.depth + 1;
            }
            if durable {
                self.base = Some(Base {
                    event,
                    depth,
                    hashes,
                    row_sources: journals.len(),
                });
                self.store.clean = clean;
                self.journal_bytes = journals.values().map(Journal::bytes).sum();
                self.journals = journals;
            }
        }
        snapshot["bindings"] = Json::Object(bindings);
        snapshot["collections"] = Json::Array(bodies);
        snapshot["links"] = Json::Array(links);
        Ok(snapshot)
    }
}
