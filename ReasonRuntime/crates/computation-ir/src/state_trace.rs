//! Incremental state tracing. Only writes visit a collection; loop boundaries
//! retain hashes and changes, never a copy of the whole environment.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};

use crate::value::{to_json, Value};
use crate::vm::{managed_memory::encoded, ExecutionControl, RuntimeError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceMode {
    Off,
    Delta,
    Full,
    Sampled,
}

#[derive(Clone, Debug)]
pub struct TraceConfig {
    pub mode: TraceMode,
    pub checkpoint_interval: u64,
    pub max_bytes: usize,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            mode: TraceMode::Delta,
            checkpoint_interval: 1_000,
            max_bytes: 104_857_600,
        }
    }
}

impl TraceConfig {
    pub fn from_json(value: &Json) -> Result<Self, RuntimeError> {
        if value
            .get("enabled")
            .is_some_and(|value| !value.is_boolean())
            || value.get("mode").is_some_and(|value| !value.is_string())
        {
            return Err(RuntimeError::new(
                "TRACE-DELTA-001",
                "trace enabled/mode have invalid types",
            ));
        }
        let mode = match value.get("mode").and_then(Json::as_str) {
            Some("off") => TraceMode::Off,
            Some("delta") => TraceMode::Delta,
            Some("full") => TraceMode::Full,
            Some("sampled") => TraceMode::Sampled,
            None if value.get("enabled").and_then(Json::as_bool) == Some(false) => TraceMode::Off,
            None => TraceMode::Delta,
            _ => return Err(RuntimeError::new("TRACE-DELTA-001", "invalid trace mode")),
        };
        let mut config = Self {
            mode,
            ..Self::default()
        };
        if let Some(value) = value.get("checkpoint_interval") {
            config.checkpoint_interval = value.as_u64().ok_or_else(|| {
                RuntimeError::new(
                    "TRACE-DELTA-001",
                    "checkpoint_interval must be a nonnegative integer",
                )
            })?;
        }
        if let Some(value) = value.get("max_bytes") {
            config.max_bytes = value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| {
                    RuntimeError::new("TRACE-DELTA-001", "max_bytes must be a nonnegative integer")
                })?;
        }
        Ok(config)
    }
}

pub fn visible(name: &str) -> bool {
    !["__for_", "__trace_", "__opt_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

type Path = Vec<String>;
type Identity = (u8, usize);

fn identity(value: &Value) -> Option<Identity> {
    match value {
        Value::Collection(value) => Some((5, Rc::as_ptr(value) as usize)),
        Value::MapEntry(value) | Value::Array(value) => Some((0, Rc::as_ptr(value) as usize)),
        Value::Struct(value) => Some((1, Rc::as_ptr(value) as usize)),
        Value::ArrayBuilder(value) => Some((2, Rc::as_ptr(value) as usize)),
        Value::ReasonObject(value) => Some((3, Rc::as_ptr(value) as usize)),
        Value::ReasonTransaction(value) => Some((4, Rc::as_ptr(value) as usize)),
        _ => None,
    }
}

fn pointer(path: &[String]) -> String {
    path.iter()
        .map(|part| format!("/{}", part.replace('~', "~0").replace('/', "~1")))
        .collect()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LoopFrame {
    iteration: i64,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct TraceState {
    state: BTreeMap<String, Json>,
    digest: [u8; 32],
    #[serde(skip)]
    aliases: HashMap<Identity, BTreeSet<Path>>,
    loops: HashMap<String, Vec<LoopFrame>>,
    previous_hash: Option<String>,
    changes: Vec<Json>,
    // Lazily enabled only by a metered execution. Restore starts cold.
    #[serde(skip)]
    charges: std::cell::Cell<Option<(u64, u64)>>,
    pub previous_event_id: Option<u64>,
    pub frame_id: u64,
}

impl TraceState {
    pub(crate) fn restore_aliases(&mut self, new: &mut Self) {
        self.aliases = std::mem::take(&mut new.aliases);
    }
    pub(crate) fn managed_bytes(&self) -> u64 {
        let (state, changes) = self.charges.get().unwrap_or_else(|| {
            let sizes = (encoded(&self.state), encoded(&self.changes));
            self.charges.set(Some(sizes));
            sizes
        });
        state + changes
    }
    pub(crate) fn scan_managed_bytes(&self) -> u64 {
        encoded(&self.state).saturating_add(encoded(&self.changes))
    }

    pub fn new<'v>(env: impl IntoIterator<Item = (&'v str, &'v Value)>) -> Self {
        let mut result = Self::default();
        for (name, value) in env {
            result.assign(name, None, value);
        }
        result
    }

    pub fn hash(&self) -> String {
        let digest = Sha256::digest(self.digest);
        format!("sha256-xor-leaves/1:{digest:x}")
    }

    pub fn checkpoint(&self) -> Json {
        json!(self.state)
    }

    pub fn begin(&mut self, loop_id: &str, iteration: i64) {
        if self.previous_hash.is_none() {
            self.previous_hash = Some(self.hash());
        }
        self.loops
            .entry(loop_id.to_owned())
            .or_default()
            .push(LoopFrame { iteration });
    }

    pub fn end(&mut self, loop_id: &str) -> Result<Json, RuntimeError> {
        let frame = self
            .loops
            .get_mut(loop_id)
            .and_then(Vec::pop)
            .ok_or_else(|| RuntimeError::new("TRACE-DELTA-001", "loop trace frame is missing"))?;
        let mut event = self.flush();
        event["loop_id"] = json!(loop_id);
        event["iteration"] = json!(frame.iteration);
        event["condition"] = json!(true);
        Ok(event)
    }

    pub fn finish(&mut self) -> Option<Json> {
        if self.previous_hash.is_some() && !self.changes.is_empty() {
            let mut event = self.flush();
            event["operation"] = json!("state_finalize");
            Some(event)
        } else {
            None
        }
    }

    fn flush(&mut self) -> Json {
        if let Some((state, _)) = self.charges.get() {
            self.charges.set(Some((state, 2)));
        }
        let resulting = self.hash();
        let previous = self.previous_hash.replace(resulting.clone());
        json!({
            "frame_id": self.frame_id,
            "parent_event_id": self.previous_event_id,
            "previous_state_hash": previous,
            "changes": std::mem::take(&mut self.changes),
            "resulting_state_hash": resulting,
        })
    }

    pub fn assign(&mut self, name: &str, previous: Option<&Value>, value: &Value) {
        if !visible(name) {
            return;
        }
        let path = vec![name.to_owned()];
        if let Some(previous) = previous {
            self.register(previous, &path, false);
        }
        self.replace(&path, to_json(value));
        self.register(value, &path, true);
    }

    /// A mutable object can be reachable through several bindings, nested
    /// fields, or suspended callers. The identity index updates every alias
    /// without scanning unrelated rows on each write.
    pub fn mutation(
        &mut self,
        owner: &Value,
        suffix: &[String],
        previous: Option<&Value>,
        value: &Value,
    ) {
        let paths = identity(owner)
            .and_then(|id| self.aliases.get(&id))
            .cloned()
            .unwrap_or_default();
        for mut path in paths {
            path.extend_from_slice(suffix);
            if let Some(previous) = previous {
                self.register(previous, &path, false);
            }
            self.replace(&path, to_json(value));
            self.register(value, &path, true);
        }
    }

    fn register(&mut self, value: &Value, path: &Path, add: bool) {
        if let Some(id) = identity(value) {
            if add {
                let paths = self.aliases.entry(id).or_default();
                if !paths.insert(path.clone()) {
                    return;
                }
            } else if let Some(paths) = self.aliases.get_mut(&id) {
                if !paths.remove(path) {
                    return;
                }
                if paths.is_empty() {
                    self.aliases.remove(&id);
                }
            } else {
                return;
            }
        }
        self.register_children(value, path, add);
    }

    pub(crate) fn collection_append(&mut self, owner: &Value, row: &Value) {
        let Some(paths) = identity(owner)
            .and_then(|id| self.aliases.get(&id))
            .cloned()
        else {
            return;
        };
        for path in paths {
            let index = self.trace_rows(&path).len();
            let child = row_path(&path, index);
            self.register(row, &child, true);
            let value = to_json(row);
            let mut delta = length_delta(&path, index, index + 1);
            hash_tree(&child, &value, &mut delta);
            xor(&mut self.digest, &delta);
            self.record_row(&child, &value, true, index > 0);
            self.trace_rows(&path).push(value);
        }
    }

    // Run after budget admission, while the physical slot still exists.
    // The trace uses dense ordinals even when the VM holds vacant slots.
    pub(crate) fn collection_remove(
        &mut self,
        owner: &Value,
        slot: usize,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        let Some(paths) = identity(owner)
            .and_then(|id| self.aliases.get(&id))
            .cloned()
        else {
            return Ok(());
        };
        let Value::Collection(c) = owner else {
            unreachable!()
        };
        let c = c.borrow();
        let suffix = &c.rows[slot + 1..];
        let len = c.len();
        let mut index = len - 1;
        if len == c.rows.len() {
            index = slot;
        } else {
            for item in suffix {
                control.check()?;
                index -= usize::from(item.is_some());
            }
        }
        for path in paths {
            let child = row_path(&path, index);
            let mut delta = length_delta(&path, len, len - 1);
            let rows = self.trace_rows(&path);
            debug_assert_eq!(rows.len(), len);
            hash_tree(&child, &rows[index], &mut delta);
            // Positional hashes change for shifted rows, but replay needs
            // just one logical deletion. Never walk the unchanged prefix.
            for (i, row) in rows.iter().enumerate().skip(index + 1) {
                control.check()?;
                hash_tree(&row_path(&path, i), row, &mut delta);
                hash_tree(&row_path(&path, i - 1), row, &mut delta);
            }
            let old = rows.remove(index);
            xor(&mut self.digest, &delta);
            self.record_row(&child, &old, false, len > 1);
            if c.map {
                self.register(c.rows[slot].as_ref().unwrap(), &child, false);
                // Move left to right so repeated references cannot overwrite
                // a still-live alias. Set keys have no mutable descendants.
                for (offset, row) in suffix.iter().flatten().enumerate() {
                    control.check()?;
                    self.register(row, &row_path(&path, index + offset + 1), false);
                    self.register(row, &row_path(&path, index + offset), true);
                }
            }
        }
        Ok(())
    }

    fn trace_rows(&mut self, path: &Path) -> &mut Vec<Json> {
        self.state
            .get_mut(&path[0])
            .unwrap()
            .pointer_mut(&pointer(&path[1..]))
            .and_then(Json::as_array_mut)
            .expect("registered collection path")
    }

    fn record_row(&mut self, child: &Path, row: &Json, add: bool, comma: bool) {
        let start = self.changes.len();
        if self.previous_hash.is_some() {
            diff(
                (!add).then_some(row),
                add.then_some(row),
                child,
                &mut self.changes,
            );
        }
        if let Some((state, changes)) = self.charges.get() {
            let bytes = encoded(row) + u64::from(comma);
            let state = if add { state + bytes } else { state - bytes };
            self.update_charges(state, changes, start);
        }
    }

    fn update_charges(&self, state: u64, mut changes: u64, start: usize) {
        for (i, change) in self.changes.iter().enumerate().skip(start) {
            changes += encoded(change) + u64::from(i > 0);
        }
        self.charges.set(Some((state, changes)));
    }

    fn register_children(&mut self, value: &Value, path: &Path, add: bool) {
        match value {
            Value::Collection(c) => {
                for (index, item) in c.borrow().live().enumerate() {
                    let mut child = path.clone();
                    child.push(index.to_string());
                    self.register(item, &child, add);
                }
            }
            Value::MapEntry(items) | Value::Array(items) => {
                for (index, item) in items.borrow().iter().enumerate() {
                    let mut child = path.clone();
                    child.push(index.to_string());
                    self.register(item, &child, add);
                }
            }
            Value::Struct(value) => {
                for (name, field) in value.fields.borrow().iter() {
                    let mut child = path.clone();
                    child.extend(["fields".to_owned(), name.clone()]);
                    self.register(field, &child, add);
                }
            }
            Value::Optional(Some(value)) => {
                let mut child = path.clone();
                child.push("value".to_owned());
                self.register(value, &child, add);
            }
            _ => {}
        }
    }

    fn replace(&mut self, path: &Path, value: Json) {
        let old = if path.len() == 1 {
            self.state.insert(path[0].clone(), value)
        } else {
            let root = self.state.get_mut(&path[0]).expect("registered trace root");
            let target = root
                .pointer_mut(&pointer(&path[1..]))
                .expect("registered trace path");
            Some(std::mem::replace(target, value))
        };
        let current = if path.len() == 1 {
            &self.state[&path[0]]
        } else {
            self.state[&path[0]]
                .pointer(&pointer(&path[1..]))
                .expect("registered trace path")
        };
        if old.as_ref() == Some(current) {
            return;
        }
        let mut contribution = [0u8; 32];
        if let Some(old) = &old {
            hash_tree(path, old, &mut contribution);
        }
        hash_tree(path, current, &mut contribution);
        xor(&mut self.digest, &contribution);
        let start = self.changes.len();
        if self.previous_hash.is_some() {
            diff(old.as_ref(), Some(current), path, &mut self.changes);
        }
        if let Some((mut state, changes)) = self.charges.get() {
            state += encoded(current);
            if let Some(old) = old.as_ref() {
                state -= encoded(old);
            } else {
                state += encoded(&path[0]) + 1 + u64::from(self.state.len() > 1);
            }
            self.update_charges(state, changes, start);
        }
    }
}

fn row_path(path: &[String], index: usize) -> Path {
    let mut child = path.to_vec();
    child.push(index.to_string());
    child
}

fn length_delta(path: &[String], before: usize, after: usize) -> [u8; 32] {
    let mut delta = [0; 32];
    for len in [before, after] {
        hash_leaf(path, &json!({"array_length": len}), &mut delta);
    }
    delta
}

fn xor(target: &mut [u8; 32], value: &[u8; 32]) {
    for (target, value) in target.iter_mut().zip(value) {
        *target ^= value;
    }
}

#[cfg(test)]
thread_local! {
    static HASHED_LEAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn hash_leaf(path: &[String], marker: &Json, result: &mut [u8; 32]) {
    #[cfg(test)]
    HASHED_LEAVES.with(|n| n.set(n.get() + 1));
    let mut hasher = Sha256::new();
    serde_json::to_writer(&mut hasher, &(path, marker)).expect("JSON state leaf");
    xor(result, &hasher.finalize().into());
}

fn hash_tree(path: &[String], value: &Json, result: &mut [u8; 32]) {
    match value {
        Json::Array(items) => {
            hash_leaf(path, &json!({"array_length": items.len()}), result);
            for (index, item) in items.iter().enumerate() {
                let mut child = path.to_vec();
                child.push(index.to_string());
                hash_tree(&child, item, result);
            }
        }
        Json::Object(fields) => {
            hash_leaf(path, &json!({"object": true}), result);
            for (name, item) in fields {
                let mut child = path.to_vec();
                child.push(name.clone());
                hash_tree(&child, item, result);
            }
        }
        scalar => hash_leaf(path, scalar, result),
    }
}

fn diff(old: Option<&Json>, new: Option<&Json>, path: &[String], changes: &mut Vec<Json>) {
    if old == new {
        return;
    }
    match (old, new) {
        (Some(Json::Object(a)), Some(Json::Object(b))) => {
            let keys: std::collections::BTreeSet<_> = a.keys().chain(b.keys()).collect();
            for key in keys {
                let mut child = path.to_vec();
                child.push(key.clone());
                diff(a.get(key), b.get(key), &child, changes);
            }
        }
        (Some(Json::Array(a)), Some(Json::Array(b))) => {
            for index in 0..a.len().min(b.len()) {
                let mut child = path.to_vec();
                child.push(index.to_string());
                diff(a.get(index), b.get(index), &child, changes);
            }
            for index in (b.len()..a.len()).rev() {
                let mut child = path.to_vec();
                child.push(index.to_string());
                diff(a.get(index), None, &child, changes);
            }
            for index in a.len()..b.len() {
                let mut child = path.to_vec();
                child.push(index.to_string());
                diff(None, b.get(index), &child, changes);
            }
        }
        (Some(a), Some(b))
            if !a.is_array() && !a.is_object() && !b.is_array() && !b.is_object() =>
        {
            changes
                .push(json!({"operation": "replace", "path": pointer(path), "old": a, "new": b}));
        }
        _ => {
            // Containers are represented by empty nodes plus child edits;
            // even replacing an Array never embeds its complete snapshot.
            if let Some(old) = old {
                children(old, path, changes, false);
                changes.push(json!({"operation": "remove", "path": pointer(path), "old": empty(old), "new": null}));
            }
            if let Some(new) = new {
                changes.push(json!({"operation": "add", "path": pointer(path), "old": null, "new": empty(new)}));
                children(new, path, changes, true);
            }
        }
    }
}

fn empty(value: &Json) -> Json {
    match value {
        Json::Array(_) => json!([]),
        Json::Object(_) => json!({}),
        _ => value.clone(),
    }
}

fn children(value: &Json, path: &[String], changes: &mut Vec<Json>, add: bool) {
    let items: Vec<_> = match value {
        Json::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, value)| (i.to_string(), value))
            .collect(),
        Json::Object(fields) => {
            let mut items: Vec<_> = fields
                .iter()
                .map(|(key, value)| (key.clone(), value))
                .collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            items
        }
        _ => Vec::new(),
    };
    let items: Box<dyn Iterator<Item = _>> = if add {
        Box::new(items.into_iter())
    } else {
        Box::new(items.into_iter().rev())
    };
    for (key, value) in items {
        let mut child = path.to_vec();
        child.push(key);
        if add {
            diff(None, Some(value), &child, changes);
        } else {
            diff(Some(value), None, &child, changes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::Collection;
    use std::cell::RefCell;

    #[test]
    fn tail_edits_only_visit_the_new_row_and_length_markers() {
        for map in [false, true] {
            for n in [1, 1024] {
                let mut c = Collection::build(map, &[], || Ok(())).unwrap();
                for i in 0..n {
                    c.append(&Value::Int(i), map.then_some(&Value::Int(0)))
                        .unwrap();
                }
                let c = Rc::new(RefCell::new(c));
                let owner = Value::Collection(c.clone());
                let mut state = TraceState::new([("xs", &owner)]);
                let original = state.hash();
                state.begin("loop", 1);
                state.managed_bytes();
                // Any attempt to serialize or re-register the first pair will fail.
                let first = c.borrow().rows[0].clone().unwrap();
                let guard = match &first {
                    Value::MapEntry(pair) => Some(pair.borrow_mut()),
                    _ => None,
                };
                HASHED_LEAVES.with(|count| count.set(0));
                let row = c
                    .borrow_mut()
                    .append(&Value::Int(n), map.then_some(&Value::Int(1)))
                    .unwrap();
                state.collection_append(&owner, &row);
                assert_eq!(state.managed_bytes(), state.scan_managed_bytes());
                state
                    .collection_remove(&owner, n as usize, &ExecutionControl::default())
                    .unwrap();
                drop(guard); // The VM may compact the storage after tracing.
                c.borrow_mut().remove(n as usize).unwrap();
                assert_eq!(state.hash(), original);
                assert_eq!(state.managed_bytes(), state.scan_managed_bytes());
                assert_eq!(
                    HASHED_LEAVES.with(|count| count.get()),
                    if map { 10 } else { 6 }
                );
            }
        }
    }
}
