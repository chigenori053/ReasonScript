//! Incremental state tracing. Only writes visit a collection; loop boundaries
//! retain hashes and changes, never a copy of the whole environment.

mod keyed;
mod slots;
use slots::Slots;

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
    pub keyed_hash: bool,
    pub checkpoint_interval: u64,
    pub max_bytes: usize,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            mode: TraceMode::Delta,
            keyed_hash: false,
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
        let keyed_hash = match value.get("state_hash") {
            None => false,
            Some(Json::String(name)) if name == "positional" => false,
            Some(Json::String(name))
                if name == "keyed" && matches!(mode, TraceMode::Delta | TraceMode::Sampled) =>
            {
                true
            }
            _ => {
                return Err(RuntimeError::new(
                    "TRACE-DELTA-001",
                    "state_hash must be positional or keyed (delta or sampled only)",
                ))
            }
        };
        let mut config = Self {
            keyed_hash,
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
    // Derived from the fingerprinted trace config and restored VM bindings.
    #[serde(skip)]
    keyed: bool,
    #[serde(skip)]
    native: BTreeSet<Path>,
    #[serde(skip)]
    native_bytes: u64,
    #[serde(skip)]
    sparse: BTreeMap<Path, Slots>,
    #[serde(skip)]
    slot_bytes: u64,
    #[cfg(test)]
    #[serde(skip)]
    moved: usize,
    #[cfg(test)]
    #[serde(skip)]
    rebound: usize,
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
    pub(crate) fn restore_aliases(&mut self, new: &mut Self) -> Result<(), RuntimeError> {
        // Execution checkpoints retain the dense wire representation.
        // Restore sparse parents first, then their physical descendants.
        for (path, slots) in &new.sparse {
            let rows = self
                .state
                .get_mut(&path[0])
                .and_then(|v| v.pointer_mut(&pointer(&path[1..])))
                .and_then(Json::as_array_mut)
                .filter(|rows| rows.len() == slots.live)
                .ok_or_else(|| {
                    RuntimeError::new("RT-CHECKPOINT-001", "invalid trace collection rows")
                })?;
            slots.expand(rows);
        }
        self.sparse = std::mem::take(&mut new.sparse);
        self.slot_bytes = new.slot_bytes;
        self.aliases = std::mem::take(&mut new.aliases);
        self.keyed = new.keyed;
        self.native = std::mem::take(&mut new.native);
        self.native_bytes = new.native_bytes;
        Ok(())
    }
    pub(crate) fn managed_bytes(&self) -> u64 {
        let (state, changes) = self.charges.get().unwrap_or_else(|| {
            // Each sparse array has live rows, so a hole adds exactly "null,".
            let holes = self
                .sparse
                .values()
                .map(|s| (s.len - s.live) as u64)
                .sum::<u64>();
            let sizes = (encoded(&self.state) - 5 * holes, encoded(&self.changes));
            self.charges.set(Some(sizes));
            sizes
        });
        state + changes + self.native_bytes + self.slot_bytes
    }
    pub(crate) fn scan_managed_bytes(&self) -> u64 {
        let dense = if self.sparse.is_empty() {
            encoded(&self.state)
        } else {
            encoded(&self.checkpoint())
        };
        dense.saturating_add(encoded(&self.changes))
            + self
                .sparse
                .iter()
                .map(|(p, s)| encoded(p) + s.extra())
                .sum::<u64>()
            + self.native.iter().map(encoded).sum::<u64>()
    }

    pub fn new<'v>(env: impl IntoIterator<Item = (&'v str, &'v Value)>) -> Self {
        Self::with_hash(env, false)
    }

    pub(crate) fn with_hash<'v>(
        env: impl IntoIterator<Item = (&'v str, &'v Value)>,
        keyed: bool,
    ) -> Self {
        let mut result = Self {
            keyed,
            ..Self::default()
        };
        for (name, value) in env {
            result.assign(name, None, value);
        }
        result
    }

    pub fn hash(&self) -> String {
        let digest = Sha256::digest(self.digest);
        let version = if self.keyed {
            "sha256-xor-keyed/1"
        } else {
            "sha256-xor-leaves/1"
        };
        format!("{version}:{digest:x}")
    }

    pub fn checkpoint(&self) -> Json {
        let mut state = json!(self.state);
        for (p, slots) in self.sparse.iter().rev() {
            slots.compact(
                state
                    .pointer_mut(&pointer(p))
                    .unwrap()
                    .as_array_mut()
                    .unwrap(),
            );
        }
        state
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
        for mut path in self.paths(owner) {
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
        for path in self.paths(owner) {
            let slot = self.trace_rows(&path).len();
            let index = self.sparse.get(&path).map_or(slot, |s| s.live);
            let child = row_path(&self.wire_path(&path), index);
            let value = to_json(row);
            let scope = self.scope(&path);
            let mut delta = match &scope {
                Some(s) if s.direct() => {
                    let prev = index.checked_sub(1).map(|i| self.physical(&path, i));
                    let rows = self.trace_rows(&path);
                    keyed::edit(&s.path, index + 1, &value, prev.map(|i| &rows[i]), None)
                }
                Some(s) => s.enclosing_hash(self),
                None => {
                    let mut delta = length_delta(&child[..child.len() - 1], index, index + 1);
                    hash_tree(&child, &value, &mut delta);
                    delta
                }
            };
            self.record_row(&child, &value, true, index > 0);
            self.trace_rows(&path).push(value);
            if let Some(slots) = self.sparse.get_mut(&path) {
                self.slot_bytes -= slots.extra();
                slots.push();
                self.slot_bytes += slots.extra();
            }
            self.register(row, &row_path(&path, slot), true);
            if let Some(s) = scope.filter(|s| !s.direct()) {
                xor(&mut delta, &s.enclosing_hash(self));
            }
            xor(&mut self.digest, &delta);
        }
    }

    fn physical(&self, path: &Path, index: usize) -> usize {
        self.sparse
            .get(path)
            .map_or(index, |slots| slots.select(index))
    }

    // The VM still owns the original rows here. Aliases use physical paths
    // and only need rebasing when the VM itself compacts the collection.
    pub(crate) fn collection_remove(
        &mut self,
        owner: &Value,
        slot: usize,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        let Value::Collection(c) = owner else {
            unreachable!()
        };
        let c = c.borrow();
        let len = c.len();
        for path in self.paths(owner) {
            control.check()?;
            let wire = self.wire_path(&path);
            let index = self.sparse.get(&path).map_or(slot, |s| s.rank(slot));
            let child = row_path(&wire, index);
            let scope = self.scope(&path);
            // Detach the removed subtree in dense form for hashing and replay.
            if c.map {
                self.register(
                    c.rows[slot].as_ref().unwrap(),
                    &row_path(&path, slot),
                    false,
                );
            }
            let mut delta = match &scope {
                Some(s) if s.direct() => {
                    let prev = index.checked_sub(1).map(|i| self.physical(&path, i));
                    let next = (index + 1 < len).then(|| self.physical(&path, index + 1));
                    let rows = self.trace_rows(&path);
                    keyed::edit(
                        &s.path,
                        len,
                        &rows[slot],
                        prev.map(|i| &rows[i]),
                        next.map(|i| &rows[i]),
                    )
                }
                Some(s) => s.enclosing_hash(self),
                None => {
                    let mut delta = length_delta(&wire, len, len - 1);
                    let rows = self.state[&path[0]]
                        .pointer(&pointer(&path[1..]))
                        .unwrap()
                        .as_array()
                        .unwrap();
                    hash_tree(&child, &rows[slot], &mut delta);
                    let mut ordinal = index;
                    let has_nested = self
                        .sparse
                        .range((
                            std::ops::Bound::Excluded(path.clone()),
                            std::ops::Bound::Unbounded,
                        ))
                        .next()
                        .is_some_and(|(p, _)| p.starts_with(&path));
                    for (i, item) in c.rows[slot + 1..].iter().enumerate() {
                        control.check()?;
                        if item.is_none() {
                            continue;
                        }
                        let physical = slot + 1 + i;
                        ordinal += 1;
                        let row = if !has_nested {
                            std::borrow::Cow::Borrowed(&rows[physical])
                        } else {
                            self.dense_at(&row_path(&path, physical))
                        };
                        hash_tree(&row_path(&wire, ordinal), &row, &mut delta);
                        hash_tree(&row_path(&wire, ordinal - 1), &row, &mut delta);
                    }
                    delta
                }
            };
            let old = self.trace_rows(&path)[slot].take();
            if c.needs_compaction() {
                let mut slots = self.detach(&path).unwrap_or_else(|| Slots::dense(len));
                slots.remove(slot);
                self.compact_rows(&path, &c, &slots, slot, control)?;
            } else if let Some(slots) = self.sparse.get_mut(&path) {
                slots.remove(slot);
                self.slot_bytes += crate::vm::managed_memory::SLOT;
            } else {
                let mut slots = Slots::dense(len);
                slots.remove(slot);
                self.install(&path, slots);
            }
            if let Some(s) = scope.filter(|s| !s.direct()) {
                xor(&mut delta, &s.enclosing_hash(self));
            }
            xor(&mut self.digest, &delta);
            self.record_row(&child, &old, false, len > 1);
        }
        Ok(())
    }

    fn compact_rows(
        &mut self,
        path: &Path,
        c: &crate::collection::Collection,
        slots: &Slots,
        slot: usize,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        // Unregister before moving JSON, then register the relocated
        // subtrees. Nested sparse collections follow their parent.
        for add in [false, true] {
            if add {
                slots.compact(self.trace_rows(path));
            }
            if !c.map {
                continue;
            }
            let mut dense = 0;
            for (i, item) in c.rows.iter().enumerate() {
                control.check()?;
                let Some(row) = item else { continue };
                if i == slot {
                    continue;
                }
                if dense != i {
                    let child = row_path(path, if add { dense } else { i });
                    self.register(row, &child, add);
                    #[cfg(test)]
                    if add {
                        self.rebound += 1;
                    }
                }
                dense += 1;
            }
        }
        #[cfg(test)]
        {
            self.moved += slots.live;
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
                if self.keyed {
                    if add && self.native.insert(path.clone()) {
                        self.native_bytes += encoded(path);
                    } else if !add && self.native.remove(path) {
                        self.native_bytes -= encoded(path);
                    }
                }
                let c = c.borrow();
                if add && c.rows.len() != c.len() {
                    let mut slots = Slots::dense(c.rows.len());
                    for (i, row) in c.rows.iter().enumerate() {
                        if row.is_none() {
                            slots.remove(i);
                        }
                    }
                    slots.expand(self.trace_rows(path));
                    self.install(path, slots);
                }
                if c.map {
                    for (slot, row) in c.rows.iter().enumerate() {
                        if let Some(row) = row {
                            self.register(row, &row_path(path, slot), add);
                        }
                    }
                }
                if !add {
                    if let Some(slots) = self.detach(path) {
                        slots.compact(self.trace_rows(path));
                    }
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
        let wire = self.wire_path(path);
        let scope = self.scope(path);
        let mut contribution = scope.as_ref().map_or([0; 32], |s| s.enclosing_hash(self));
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
        match scope {
            Some(s) if !s.direct() => xor(&mut contribution, &s.enclosing_hash(self)),
            Some(s) => {
                if let Some(old) = &old {
                    keyed::tree(&s.path, old, &mut contribution);
                }
                keyed::tree(&s.path, current, &mut contribution);
            }
            None => {
                if let Some(old) = &old {
                    hash_tree(&wire, old, &mut contribution);
                }
                hash_tree(&wire, current, &mut contribution);
            }
        }
        xor(&mut self.digest, &contribution);
        let start = self.changes.len();
        if self.previous_hash.is_some() {
            diff(old.as_ref(), Some(current), &wire, &mut self.changes);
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

    #[test]
    fn non_compacting_front_removals_leave_survivors_in_place() {
        let mut c = Collection::build(true, &[], || Ok(())).unwrap();
        for i in 0..130 {
            c.append(&Value::Int(i), Some(&Value::Int(i))).unwrap();
        }
        let c = Rc::new(RefCell::new(c));
        let owner = Value::Collection(c.clone());
        let Value::MapEntry(last) = c.borrow().rows[129].clone().unwrap() else {
            unreachable!()
        };
        for keyed in [true, false] {
            let mut state = TraceState::with_hash([("m", &owner)], keyed);
            let before = &state.state["m"][129] as *const Json;
            // Borrowing the survivor detects any re-registration of its fields.
            let guard = last.borrow_mut();
            let slot = usize::from(!keyed);
            state
                .collection_remove(&owner, slot, &ExecutionControl::default())
                .unwrap();
            c.borrow_mut().remove(slot).unwrap();
            drop(guard);
            assert_eq!(&state.state["m"][129] as *const Json, before);
            assert_eq!(state.state["m"][129], json!([129, 129]));
            assert_eq!((state.moved, state.rebound), (0, 0));
            assert_eq!(state.checkpoint()["m"], to_json(&owner));
        }
    }

    #[test]
    fn front_removal_hash_work_is_linear_across_compactions() {
        for map in [false, true] {
            for n in [16usize, 1024] {
                let mut c = Collection::build(map, &[], || Ok(())).unwrap();
                for i in 0..n {
                    c.append(&Value::Int(i as i64), map.then_some(&Value::Int(1)))
                        .unwrap();
                }
                let c = Rc::new(RefCell::new(c));
                let owner = Value::Collection(c.clone());
                let mut state = TraceState::with_hash([("xs", &owner)], true);
                let mut work = 0;
                for i in 0..n {
                    let slot = c.borrow().position(&Value::Int(i as i64)).unwrap().unwrap();
                    HASHED_LEAVES.with(|count| count.set(0));
                    state
                        .collection_remove(&owner, slot, &ExecutionControl::default())
                        .unwrap();
                    work += HASHED_LEAVES.with(|count| count.get());
                    c.borrow_mut().remove(slot).unwrap();
                    if let Some(slots) = state.sparse.get(&vec!["xs".to_owned()]) {
                        assert!(slots.len < 2 * slots.live);
                    }
                    if (n - i - 1).is_power_of_two() || i + 1 == n {
                        let rebuilt = TraceState::with_hash([("xs", &owner)], true);
                        assert_eq!(state.hash(), rebuilt.hash());
                    }
                }
                assert_eq!(work, n * (5 + usize::from(map)) - 2);
                // Positional mode hashes both length markers, the removed
                // row, and every surviving row at its old and new index.
                let positional = 2 * n + n * n * if map { 3 } else { 1 };
                if n == 1024 {
                    assert!(work * 100 <= positional);
                    let shifted = n * (n - 1) / 2;
                    assert_eq!(state.moved, n - 1);
                    assert_eq!(state.rebound, if map { n - 1 } else { 0 });
                    assert!(state.moved * 100 <= shifted);
                    assert!(state.rebound * 100 <= shifted);
                    assert!(state.sparse.is_empty());
                    assert_eq!(state.slot_bytes, 0);
                }
            }
        }
    }
}
