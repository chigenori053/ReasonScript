//! Incremental state tracing. Only writes visit a collection; loop boundaries
//! retain hashes and changes, never a copy of the whole environment.

mod changes;
mod keyed;
mod leaves;
mod rows;
mod shared;
mod slots;
mod snapshot;
use leaves::{hash_leaf, Leaves};
use slots::Slots;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::Weak;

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
    pub shared_changes: bool,
    pub auto_changes: bool,
    pub dictionary_changes: bool,
    pub shared_checkpoints: bool,
    pub incremental_checkpoints: bool,
    pub row_checkpoints: bool,
    pub checkpoint_interval: u64,
    pub max_bytes: usize,
}

impl Default for TraceConfig {
    fn default() -> Self {
        Self {
            mode: TraceMode::Delta,
            keyed_hash: false,
            shared_changes: false,
            auto_changes: false,
            dictionary_changes: false,
            shared_checkpoints: false,
            incremental_checkpoints: false,
            row_checkpoints: false,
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
        let shared_changes = match value.get("change_format") {
            None => false,
            Some(Json::String(name)) if name == "expanded" => false,
            Some(Json::String(name))
                if matches!(name.as_str(), "shared" | "auto" | "dictionary")
                    && matches!(mode, TraceMode::Delta | TraceMode::Sampled) =>
            {
                true
            }
            _ => {
                return Err(RuntimeError::new(
                    "TRACE-DELTA-001",
                    "change_format must be expanded, shared, auto or dictionary (delta or sampled only)",
                ))
            }
        };
        let shared_checkpoints = match value.get("checkpoint_format") {
            None => false,
            Some(Json::String(name)) if name == "dense" => false,
            Some(Json::String(name))
                if matches!(name.as_str(), "shared" | "incremental" | "row-delta")
                    && matches!(mode, TraceMode::Delta | TraceMode::Sampled) =>
            {
                true
            }
            _ => return Err(RuntimeError::new(
                "TRACE-DELTA-001",
                "checkpoint_format must be dense, shared, incremental or row-delta (delta or sampled only)",
            )),
        };
        let mut config = Self {
            shared_checkpoints,
            shared_changes,
            auto_changes: value["change_format"] == "auto",
            dictionary_changes: value["change_format"] == "dictionary",
            incremental_checkpoints: matches!(
                value["checkpoint_format"].as_str(),
                Some("incremental" | "row-delta")
            ),
            row_checkpoints: value["checkpoint_format"] == "row-delta",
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
    let mut result = String::with_capacity(path.iter().map(|s| s.len() + 1).sum());
    for part in path {
        result.push('/');
        if part.contains(['~', '/']) {
            result.push_str(&part.replace('~', "~0").replace('/', "~1"));
        } else {
            result.push_str(part);
        }
    }
    result
}

#[derive(serde::Serialize, serde::Deserialize)]
struct LoopFrame {
    iteration: i64,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct TraceState {
    state: BTreeMap<String, Json>,
    digest: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<snapshot::Base>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    journals: BTreeMap<String, rows::Journal>,
    #[serde(skip)]
    journal_bytes: u64,
    #[serde(skip)]
    aliases: HashMap<Identity, BTreeSet<Path>>,
    // Derived from the fingerprinted trace config and restored VM bindings.
    #[serde(skip)]
    keyed: bool,
    #[serde(skip)]
    store: shared::Store,
    #[serde(skip)]
    leaf_cache: leaves::Cache,
    #[serde(skip)]
    projections: shared::Projections,
    #[serde(skip)]
    last_projection: Weak<shared::Projection>,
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
    #[serde(skip)]
    pub(crate) shared_changes: bool,
    #[serde(skip)]
    pub(crate) auto_changes: bool,
    #[serde(skip)]
    last_paths: Option<usize>,
    #[serde(skip)]
    pub(crate) dictionary: Option<changes::Dictionary>,
    // Lazily enabled only by a metered execution. Restore starts cold.
    #[serde(skip)]
    charges: std::cell::Cell<Option<(u64, u64)>>,
    pub previous_event_id: Option<u64>,
    pub frame_id: u64,
}

impl TraceState {
    pub(crate) fn restore_aliases(
        &mut self,
        new: &mut Self,
        shared: bool,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        // The shared checkpoint refers to this frame's restored locals.
        // Validate the reconstructed state without expanding each alias.
        let valid = if shared {
            self.state.is_empty() && self.digest == new.digest && self.valid_base()
        } else {
            new.matches_dense(&self.state)
        };
        if !valid {
            return Err(RuntimeError::new(
                "RT-CHECKPOINT-001",
                "trace bindings differ from restored frame",
            ));
        }
        self.state = std::mem::take(&mut new.state);
        self.store = std::mem::take(&mut new.store);
        self.sparse = std::mem::take(&mut new.sparse);
        self.slot_bytes = new.slot_bytes;
        self.aliases = std::mem::take(&mut new.aliases);
        self.keyed = new.keyed;
        self.shared_changes = new.shared_changes;
        self.auto_changes = new.auto_changes;
        if new.dictionary.is_some() {
            self.dictionary = Some(changes::Dictionary::restore(&self.changes, control)?);
        }
        if self.shared_changes {
            self.last_paths = self.changes.iter().rposition(|c| c["paths"].is_array());
        }
        self.restore_journals(control)
    }
    pub(crate) fn managed_bytes(&self) -> u64 {
        let (state, changes) = self.charges.get().unwrap_or_else(|| {
            // Each sparse array has live rows, so a hole adds exactly "null,".
            let holes = self
                .sparse
                .values()
                .map(|s| (s.len - s.live) as u64)
                .sum::<u64>();
            let sizes = (
                encoded(&self.state) + self.store.data.values().map(encoded).sum::<u64>()
                    - 5 * holes,
                encoded(&self.changes),
            );
            self.charges.set(Some(sizes));
            sizes
        });
        state
            + changes
            + self.store.bytes
            + self.slot_bytes
            + self.base_bytes()
            + self.journal_bytes
    }
    pub(crate) fn scan_managed_bytes(&self) -> u64 {
        let mut total = encoded(&self.state)
            + encoded(&self.changes)
            + self.base_bytes()
            + self
                .journals
                .values()
                .map(rows::Journal::bytes)
                .sum::<u64>();
        for (name, value) in &self.store.data {
            let path = vec![name.clone()];
            total += shared::COLLECTION_HEADER;
            if let Some(slots) = self.sparse.get(&path) {
                let mut rows = value.as_array().unwrap().clone();
                slots.compact(&mut rows);
                total += encoded(&rows) + encoded(&path) + slots.extra();
            } else {
                total += encoded(value);
            }
        }
        total
            + self
                .store
                .links
                .keys()
                .map(|p| encoded(p) + crate::vm::managed_memory::SLOT)
                .sum::<u64>()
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
        Json::Object(self.expanded().into_iter().collect())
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
        let mut event = json!({
            "frame_id": self.frame_id,
            "parent_event_id": self.previous_event_id,
            "previous_state_hash": previous,
        });
        let changes = std::mem::take(&mut self.changes);
        self.last_projection = Default::default();
        let grouped = self.last_paths.take().is_some();
        if self.auto_changes && !changes.is_empty() {
            changes::adaptive(&mut event, changes, grouped);
        } else if grouped {
            let schema = if let Some(dictionary) = &mut self.dictionary {
                dictionary.clear();
                "reasonscript-state-changes/3.0"
            } else {
                "reasonscript-state-changes/1.0"
            };
            let mut shared = json!({"schema":schema});
            shared["groups"] = Json::Array(changes);
            event["shared_changes"] = shared;
        } else {
            event["changes"] = Json::Array(changes);
        }
        event["resulting_state_hash"] = Json::String(resulting);
        event
    }

    pub fn assign(&mut self, name: &str, previous: Option<&Value>, value: &Value) {
        if !visible(name) {
            return;
        }
        if matches!(value, Value::Collection(_)) && previous.and_then(identity) == identity(value) {
            return;
        }
        let path = vec![shared::binding(name)];
        if let Some(previous) = previous {
            self.register(previous, &path, false);
        }
        let mut edits = changes::Edits::default();
        self.replace(&path, value, &mut edits);
        self.register(value, &path, true);
        self.emit_edits(edits);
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
        let paths = self.paths(owner);
        let mut edits = changes::Edits::for_targets(paths.len());
        for mut path in paths {
            path.extend_from_slice(suffix);
            if let Some(previous) = previous {
                self.register(previous, &path, false);
            }
            self.replace(&path, value, &mut edits);
            self.register(value, &path, true);
        }
        self.emit_edits(edits);
    }

    fn emit_edits(&mut self, edits: changes::Edits) {
        let start = self.changes.len();
        edits.emit(self);
        if let Some((state, changes)) = self.charges.get() {
            self.update_charges(state, changes, start);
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
            if matches!(value, Value::Collection(_)) {
                self.share(value, id, path, add);
                return;
            }
        }
        self.register_children(value, path, add);
    }

    pub(crate) fn collection_append(
        &mut self,
        owner: &Value,
        row: &Value,
        control: &ExecutionControl,
    ) -> Result<(), RuntimeError> {
        if let Some(path) = self.collection_root(owner) {
            let slot = self.trace_rows(&path).len();
            let index = self.sparse.get(&path).map_or(slot, |s| s.live);
            let value = to_json(row);
            let views = self.views(&path);
            let mut delta = [0; 32];
            for scope in enclosing_scopes(&views) {
                control.check()?;
                xor(&mut delta, &scope.enclosing_hash(self));
            }
            for (wire, mut out) in leaves::direct(&views, self.hash_cache(&views)) {
                control.check()?;
                if self.keyed {
                    let prev = index.checked_sub(1).map(|i| self.physical(&path, i));
                    let rows = self.root(&path[0]).as_array().unwrap();
                    keyed::edit(
                        wire,
                        index + 1,
                        &value,
                        prev.map(|i| &rows[i]),
                        None,
                        &mut out,
                    );
                } else {
                    length_delta(wire, index, index + 1, &mut out);
                    hash_tree(&row_path(wire, index), &value, &mut out);
                }
                xor(&mut delta, &out.digest);
            }
            self.record_row(&views, index, &value, true, index > 0);
            self.trace_rows(&path).push(value);
            if let Some(slots) = self.sparse.get_mut(&path) {
                self.slot_bytes -= slots.extra();
                slots.push();
                self.slot_bytes += slots.extra();
            }
            self.register(row, &row_path(&path, slot), true);
            for s in enclosing_scopes(&views) {
                xor(&mut delta, &s.enclosing_hash(self));
            }
            xor(&mut self.digest, &delta);
        }
        Ok(())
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
        if let Some(path) = self.collection_root(owner) {
            control.check()?;
            let index = self.sparse.get(&path).map_or(slot, |s| s.rank(slot));
            let views = self.views(&path);
            self.invalidate_rows(&path);
            // Detach the removed subtree in dense form for hashing and replay.
            if c.map {
                self.register(
                    c.rows[slot].as_ref().unwrap(),
                    &row_path(&path, slot),
                    false,
                );
            }
            let mut delta = [0; 32];
            for scope in enclosing_scopes(&views) {
                control.check()?;
                xor(&mut delta, &scope.enclosing_hash(self));
            }
            let rows = self.root(&path[0]).as_array().unwrap();
            for (wire, mut out) in leaves::direct(&views, self.hash_cache(&views)) {
                control.check()?;
                if self.keyed {
                    let prev = index.checked_sub(1).map(|i| self.physical(&path, i));
                    let next = (index + 1 < len).then(|| self.physical(&path, index + 1));
                    keyed::edit(
                        wire,
                        len,
                        &rows[slot],
                        prev.map(|i| &rows[i]),
                        next.map(|i| &rows[i]),
                        &mut out,
                    );
                } else {
                    length_delta(wire, len, len - 1, &mut out);
                    hash_tree(&row_path(wire, index), &rows[slot], &mut out);
                    let mut ordinal = index;
                    let has_nested = self
                        .store
                        .links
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
                        hash_tree(&row_path(wire, ordinal), &row, &mut out);
                        hash_tree(&row_path(wire, ordinal - 1), &row, &mut out);
                    }
                }
                xor(&mut delta, &out.digest);
            }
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
            for s in enclosing_scopes(&views) {
                xor(&mut delta, &s.enclosing_hash(self));
            }
            xor(&mut self.digest, &delta);
            self.mark_row(&path[0], index, true);
            self.record_row(&views, index, &old, false, len > 1);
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
        // Move left to right, retargeting links without ever materializing
        // nested collection payloads in the relocated rows.
        if c.map {
            let mut dense = 0;
            for (i, item) in c.rows.iter().enumerate() {
                control.check()?;
                let Some(row) = item else { continue };
                if i == slot {
                    continue;
                }
                if i != dense {
                    self.relocate(row, &row_path(path, i), dense);
                    #[cfg(test)]
                    {
                        self.rebound += 1;
                    }
                }
                dense += 1;
            }
        }
        slots.compact(self.trace_rows(path));
        #[cfg(test)]
        {
            self.moved += slots.live;
        }
        Ok(())
    }

    fn trace_rows(&mut self, path: &Path) -> &mut Vec<Json> {
        self.target(path)
            .as_array_mut()
            .expect("registered collection path")
    }

    fn record_row(
        &mut self,
        views: &shared::Views,
        index: usize,
        row: &Json,
        add: bool,
        comma: bool,
    ) {
        let start = self.changes.len();
        if self.previous_hash.is_some() {
            let old = (!add).then_some(row);
            let new = add.then_some(row);
            if matches!(views, shared::Views::Cached(_)) || (self.shared_changes && views.len() > 1)
            {
                let mut edits = Vec::new();
                diff(old, new, &[index.to_string()], &mut edits);
                match views {
                    shared::Views::Cached(p) => self.append_projected(p, edits),
                    shared::Views::Owned(views) => {
                        let paths = views.iter().map(|view| pointer(&view.wire)).collect();
                        self.append_group(paths, edits);
                    }
                }
            } else {
                for view in views.iter() {
                    diff(old, new, &row_path(&view.wire, index), &mut self.changes);
                }
            }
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
            _ => Self::visit_children(value, path, |item, child| self.register(item, child, add)),
        }
    }

    fn visit_children(value: &Value, path: &Path, mut visit: impl FnMut(&Value, &Path)) {
        match value {
            Value::MapEntry(items) | Value::Array(items) => {
                for (index, item) in items.borrow().iter().enumerate() {
                    let mut child = path.clone();
                    child.push(index.to_string());
                    visit(item, &child);
                }
            }
            Value::Struct(value) => {
                for (name, field) in value.fields.borrow().iter() {
                    let mut child = path.clone();
                    child.extend(["fields".to_owned(), name.clone()]);
                    visit(field, &child);
                }
            }
            Value::Optional(Some(value)) => {
                let mut child = path.clone();
                child.push("value".to_owned());
                visit(value, &child);
            }
            _ => {}
        }
    }

    fn replace(&mut self, path: &Path, value: &Value, edits: &mut changes::Edits) {
        // Factor a native map value into a stable collection prefix and a
        // write-local suffix. Wire paths always use dense row ordinals, even
        // when the hash uses a key token or the store has sparse slots.
        let slot = (path.len() == 3 && path[2] == "1" && self.store.data.contains_key(&path[0]))
            .then(|| path[1].parse::<usize>().expect("physical map row"));
        let journal = path.len() > 1 && self.journals.contains_key(&path[0]);
        let dense;
        let wire = if (slot.is_some() || journal) && !self.sparse.is_empty() {
            dense = self.wire_path(path);
            &dense
        } else {
            path
        };
        if journal {
            self.mark_row(&path[0], wire[1].parse().expect("collection row"), false);
        }
        let (views, relative) = if slot.is_some() {
            (self.views(&path[..1]), &wire[1..])
        } else {
            (self.views(path), &[][..])
        };
        let key;
        let hash_suffix = if let Some(i) = slot.filter(|_| self.keyed) {
            key = keyed::token(&self.root(&path[0])[i]).expect("native row key");
            std::slice::from_ref(&key)
        } else {
            relative
        };
        let mut contribution = [0; 32];
        for scope in enclosing_scopes(&views) {
            xor(&mut contribution, &scope.enclosing_hash(self));
        }
        // A direct alias can hash/diff the shared rows by reference.
        // Only the link placeholder belongs in the binding table.
        let reuse = if path.len() == 1 {
            self.collection_root(value)
        } else {
            None
        };
        let json = if reuse.is_some() {
            Json::Null
        } else {
            to_json(value)
        };
        let (old, stored) = if let Some(i) = slot {
            let old = std::mem::replace(&mut self.target(&path[..1])[i][1], json);
            (Some(old), &self.root(&path[0])[i][1])
        } else if path.len() == 1 {
            let old = self.state.insert(path[0].clone(), json);
            (old, self.root(&path[0]))
        } else {
            let old = std::mem::replace(self.target(path), json);
            (
                Some(old),
                self.root(&path[0]).pointer(&pointer(&path[1..])).unwrap(),
            )
        };
        let shared = reuse.as_ref().map(|p| self.dense_at(p));
        let current = shared.as_deref().unwrap_or(stored);
        if shared.is_none() && old.as_ref() == Some(current) {
            return;
        }
        for (prefix, mut out) in leaves::direct(&views, self.hash_cache(&views)) {
            // Batched leaves already carry the prefix. A singleton (also
            // possible at a batch boundary) needs the full hash path.
            let full;
            let wire = if prefix.is_empty() {
                hash_suffix
            } else if hash_suffix.is_empty() {
                prefix
            } else {
                full = [prefix, hash_suffix].concat();
                &full
            };
            let tree = if self.keyed { keyed::tree } else { hash_tree };
            if let Some(old) = &old {
                tree(wire, old, &mut out);
            }
            tree(wire, current, &mut out);
            xor(&mut contribution, &out.digest);
        }
        for scope in enclosing_scopes(&views) {
            xor(&mut contribution, &scope.enclosing_hash(self));
        }
        if self.previous_hash.is_some() {
            edits.record_views(self.shared_changes, views, relative, old.as_ref(), current);
        }
        if let Some((mut state, changes)) = self.charges.get() {
            state += encoded(stored);
            if let Some(old) = old.as_ref() {
                state -= encoded(old);
            } else {
                state += encoded(&path[0]) + 1 + u64::from(self.state.len() > 1);
            }
            self.charges.set(Some((state, changes)));
        }
        xor(&mut self.digest, &contribution);
    }
}

fn enclosing_scopes(views: &[shared::View]) -> impl Iterator<Item = &keyed::Scope> {
    views
        .iter()
        .filter_map(|v| v.scope.as_ref())
        .filter(|s| !s.direct())
}

fn row_path(path: &[String], index: usize) -> Path {
    let mut child = path.to_vec();
    child.push(index.to_string());
    child
}

fn length_delta(path: &[String], before: usize, after: usize, out: &mut Leaves) {
    for len in [before, after] {
        hash_leaf(path, &json!({"array_length": len}), out);
    }
}

fn xor(target: &mut [u8; 32], value: &[u8; 32]) {
    for (target, value) in target.iter_mut().zip(value) {
        *target ^= value;
    }
}

#[cfg(test)]
thread_local! {
    static PATH_SORTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PROJECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SUFFIX_PARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PATH_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static PREPARED_LEAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HASHED_LEAVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn hash_tree(path: &[String], value: &Json, result: &mut Leaves) {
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
    fn alternating_collections_reuse_sorted_paths_and_hash_inputs() {
        for (count, aliases) in [(2, 256), (4, 256), (2, 1024), (4, 1024)] {
            for keyed in [false, true] {
                let mut bindings = Vec::new();
                let mut rows = Vec::new();
                for k in 0..count {
                    let mut map = Collection::build(true, &[], || Ok(())).unwrap();
                    rows.push(map.append(&Value::Int(17), Some(&Value::Int(0))).unwrap());
                    let owner = Value::Collection(Rc::new(RefCell::new(map)));
                    for i in 0..aliases {
                        bindings.push((format!("a{k}_{i}"), owner.clone()));
                    }
                }
                let rebuild = || {
                    TraceState::with_hash(
                        bindings.iter().map(|(name, owner)| (name.as_str(), owner)),
                        keyed,
                    )
                };
                let mut state = rebuild();
                state.shared_changes = true;
                state.dictionary = Some(Default::default());
                state.begin("loop", 1);
                PROJECTIONS.with(|n| n.set(0));
                PATH_SORTS.with(|n| n.set(0));
                PATH_ENCODINGS.with(|n| n.set(0));
                SUFFIX_PARTS.with(|n| n.set(0));
                for i in 0..128 {
                    let row = &rows[i % count];
                    let Value::MapEntry(pair) = row else {
                        unreachable!()
                    };
                    let new = Value::Int(i as i64 + 1);
                    let old = std::mem::replace(&mut pair.borrow_mut()[1], new.clone());
                    state.mutation(row, &["1".into()], Some(&old), &new);
                }
                assert_eq!(PROJECTIONS.with(|n| n.get()), count);
                assert_eq!(PATH_SORTS.with(|n| n.get()), count);
                let prefixes = PATH_ENCODINGS.with(|n| n.get());
                assert_eq!(prefixes, count * aliases);
                // Include each separately encoded relative path component.
                assert!((prefixes + SUFFIX_PARTS.with(|n| n.get())) * 10 <= 128 * aliases);
                let event = state.end("loop").unwrap();
                let groups = &event["shared_changes"]["groups"];
                for i in count..128 {
                    assert_eq!(groups[i]["paths"], i % count);
                }
                assert_eq!(state.hash(), rebuild().hash());
                assert_eq!(state.managed_bytes(), state.scan_managed_bytes());
            }
        }
    }

    #[test]
    fn repeated_writes_build_sort_and_encode_aliases_once() {
        for (n, shared, width) in [
            (256, false, 1),
            (256, true, 1),
            (1024, true, 1),
            (256, false, 4),
            (256, true, 2),
            (256, true, 4),
            (1024, true, 2),
            (1024, true, 4),
        ] {
            for keyed in [false, true] {
                let names: Vec<_> = (0..n).map(|i| format!("a~/{i}")).collect();
                let mut map = Collection::build(true, &[], || Ok(())).unwrap();
                let rows: Vec<_> = (0..width)
                    .map(|i| {
                        map.append(&Value::Int(i as i64 + 17), Some(&Value::Int(0)))
                            .unwrap()
                    })
                    .collect();
                let owner = Value::Collection(Rc::new(RefCell::new(map)));
                let rebuild = || {
                    TraceState::with_hash(names.iter().map(|name| (name.as_str(), &owner)), keyed)
                };
                let mut state = rebuild();
                state.shared_changes = shared;
                PROJECTIONS.with(|n| n.set(0));
                PATH_SORTS.with(|n| n.set(0));
                PATH_ENCODINGS.with(|n| n.set(0));
                SUFFIX_PARTS.with(|n| n.set(0));
                for iteration in 0..4 {
                    state.begin("loop", iteration);
                    for i in 1..=8 {
                        let row = &rows[(i as usize - 1) % width];
                        let Value::MapEntry(pair) = row else {
                            unreachable!()
                        };
                        let new = Value::Int(8 * iteration + i);
                        let old = std::mem::replace(&mut pair.borrow_mut()[1], new.clone());
                        state.mutation(row, &["1".into()], Some(&old), &new);
                    }
                    let event = state.end("loop").unwrap();
                    if shared {
                        let groups = &event["shared_changes"]["groups"];
                        assert_eq!(groups[0]["paths"][0], "/a~0~10");
                        for i in 0..8 {
                            assert_eq!(groups[i]["edits"][0]["path"], format!("/{}/1", i % width));
                            if i > 0 {
                                assert_eq!(groups[i]["paths"], "previous");
                            }
                        }
                    } else {
                        assert_eq!(event["changes"].as_array().unwrap().len(), 8 * n);
                    }
                }
                assert_eq!(PROJECTIONS.with(|n| n.get()), 1);
                assert_eq!(PATH_SORTS.with(|n| n.get()), 1);
                assert_eq!(PATH_ENCODINGS.with(|n| n.get()), n);
                // Count even individual suffix components against the old
                // cost of encoding one complete path per alias per row switch.
                if width > 1 {
                    let parts = SUFFIX_PARTS.with(|n| n.get());
                    assert_eq!(parts, 32 * 2 * (n / 128) * if keyed { 1 } else { 2 });
                    assert!((n + parts) * 10 <= 32 * n);
                }
                assert_eq!(state.hash(), rebuild().hash());
                let projection = std::sync::Arc::downgrade(state.projections.latest().unwrap());
                state.assign(&names[0], Some(&owner), &Value::Int(0));
                assert!(projection.upgrade().is_none());
            }
        }
    }

    #[test]
    fn repeated_alias_writes_hash_only_uncached_values() {
        for keyed in [false, true] {
            for n in [256usize, 2050] {
                let names: Vec<_> = (0..n).map(|i| format!("a{i}")).collect();
                let mut map = Collection::build(true, &[], || Ok(())).unwrap();
                let row = map.append(&Value::Int(1), Some(&Value::Int(0))).unwrap();
                let owner = Value::Collection(Rc::new(RefCell::new(map)));
                let rebuild = || {
                    TraceState::with_hash(names.iter().map(|name| (name.as_str(), &owner)), keyed)
                };
                let mut state = rebuild();
                let Value::MapEntry(pair) = &row else {
                    unreachable!()
                };
                let overflow = n.saturating_sub(2048);
                for (value, expected) in [(1, 2 * n), (2, n + overflow), (1, 2 * overflow)] {
                    let new = Value::Int(value);
                    let old = std::mem::replace(&mut pair.borrow_mut()[1], new.clone());
                    HASHED_LEAVES.with(|count| count.set(0));
                    state.mutation(&row, &["1".into()], Some(&old), &new);
                    assert_eq!(HASHED_LEAVES.with(|c| c.get()), expected);
                    assert_eq!(state.projections.latest().is_some(), n <= 2048);
                    assert_eq!(state.hash(), rebuild().hash());
                }
            }
        }
    }

    #[test]
    fn aliases_prepare_each_leaf_once_per_batch_and_preserve_path_hashes() {
        let control = ExecutionControl::default();
        for n in [1usize, 2, 65, 128, 129, 257] {
            let names: Vec<_> = (0..n)
                .map(|i| format!("{}~/{i}", "別名\"\\".repeat(10)))
                .collect();
            // Keyed edits reuse both lengths. Positional map edits reuse
            // pair lengths. Set shifts evict the two old lengths before append.
            for (keyed, map, leaves, reused) in [
                (true, true, 10, 2),
                (true, false, 8, 2),
                (false, true, 34, 5),
                (false, false, 14, 0),
            ] {
                let mut c = Collection::build(map, &[], || Ok(())).unwrap();
                for i in 0..5 {
                    c.append(&Value::Int(i), map.then_some(&Value::Int(i)))
                        .unwrap();
                }
                let c = Rc::new(RefCell::new(c));
                let owner = Value::Collection(c.clone());
                let rebuild = || {
                    TraceState::with_hash(names.iter().map(|name| (name.as_str(), &owner)), keyed)
                };
                let mut state = rebuild();
                state.managed_bytes();
                state.begin("loop", 1);
                PREPARED_LEAVES.with(|count| count.set(0));
                HASHED_LEAVES.with(|count| count.set(0));
                state.collection_remove(&owner, 0, &control).unwrap();
                c.borrow_mut().remove(0).unwrap();
                let row = c
                    .borrow_mut()
                    .append(&Value::Int(5), map.then_some(&Value::Int(5)))
                    .unwrap();
                state.collection_append(&owner, &row, &control).unwrap();
                let work = HASHED_LEAVES.with(|c| c.get());
                if n == 2 {
                    assert_eq!(work, (leaves - reused) * n);
                } else {
                    // Singletons and batches of oversized escaped paths bypass reuse.
                    assert_eq!(work, leaves * n);
                }
                assert_eq!(PREPARED_LEAVES.with(|c| c.get()), leaves * n.div_ceil(128));
                assert_eq!(state.hash(), rebuild().hash());
                assert_eq!(state.managed_bytes(), state.scan_managed_bytes());
                if let Value::MapEntry(pair) = &row {
                    let new = Value::Int(99);
                    pair.borrow_mut()[1] = new.clone();
                    PREPARED_LEAVES.with(|count| count.set(0));
                    state.mutation(&row, &["1".into()], Some(&Value::Int(5)), &new);
                    assert_eq!(PREPARED_LEAVES.with(|c| c.get()), 2 * n.div_ceil(128));
                    assert_eq!(state.hash(), rebuild().hash());
                    assert_eq!(state.managed_bytes(), state.scan_managed_bytes());
                }
            }
        }
    }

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
                state
                    .collection_append(&owner, &row, &ExecutionControl::default())
                    .unwrap();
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
            let root = state.collection_root(&owner).unwrap();
            let before = &state.root(&root[0])[129] as *const Json;
            // Borrowing the survivor detects any re-registration of its fields.
            let guard = last.borrow_mut();
            let slot = usize::from(!keyed);
            state
                .collection_remove(&owner, slot, &ExecutionControl::default())
                .unwrap();
            c.borrow_mut().remove(slot).unwrap();
            drop(guard);
            assert_eq!(&state.root(&root[0])[129] as *const Json, before);
            assert_eq!(state.root(&root[0])[129], json!([129, 129]));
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
                    if let Some(slots) = state.sparse.get(&state.collection_root(&owner).unwrap()) {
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
