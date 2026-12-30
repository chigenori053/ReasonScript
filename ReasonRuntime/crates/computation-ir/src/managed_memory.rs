//! Deterministic live storage accounting. Never use allocator capacity,
//! reference counts or addresses as byte costs. Identity is only for dedup.
use super::{ByteCounter, RuntimeError, Value, Vm};
use std::collections::HashSet;
use std::rc::Rc;

#[path = "memory_ledger.rs"]
mod ledger;
pub(crate) use ledger::Shared;
pub(super) use ledger::{references, transaction_bytes};
pub(crate) const SLOT: u64 = 32;
pub(super) const HEADER: u64 = 24;

pub(crate) fn encoded<T: serde::Serialize + ?Sized>(value: &T) -> u64 {
    let mut count = ByteCounter(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0 as u64,
        Err(_) => u64::MAX,
    }
}

#[derive(Default)]
struct Storage {
    bytes: u64,
    seen: HashSet<*const ()>,
    containers: Vec<Value>,
}

impl Storage {
    fn add(&mut self, n: u64) {
        self.bytes = self.bytes.saturating_add(n);
    }

    fn first<T: ?Sized>(&mut self, value: &Rc<T>) -> bool {
        self.seen.insert(Rc::as_ptr(value).cast())
    }

    fn text(&mut self, text: &Rc<str>) {
        if self.first(text) {
            self.add(HEADER + text.len() as u64);
        }
    }

    // Handle containers iteratively, including repeated aliases and cycles.
    fn payload(&mut self, mut value: &Value) {
        while let Value::Optional(Some(inner)) = value {
            self.add(SLOT);
            value = inner;
        }
        match value {
            Value::String(s) | Value::Tensor(s) => self.text(s),
            Value::Enum {
                enum_name,
                variant_name,
            } => {
                self.text(enum_name);
                self.text(variant_name);
            }
            Value::Rows(a) if self.first(a) => self.containers.push(value.clone()),
            Value::Collection(c) if self.first(c) => self.containers.push(value.clone()),
            Value::MapEntry(a) | Value::Array(a) if self.first(a) => {
                self.containers.push(value.clone())
            }
            Value::ArrayBuilder(b) if self.first(b) => self.containers.push(value.clone()),
            Value::Struct(s) if self.first(s) => self.containers.push(value.clone()),
            Value::Json(j) if self.first(j) => self.add(HEADER.saturating_add(encoded(j.as_ref()))),
            Value::ReasonObject(o) if self.first(o) => self.add(encoded(&*o.object.borrow())),
            Value::ReasonObjectSnapshot(s) if self.first(s) => {
                self.add(encoded(&s.object));
                self.payload(&Value::ReasonObject(s.owner.clone()));
            }
            Value::ReasonTransaction(t) if self.first(t) => {
                let t = t.borrow();
                self.add(encoded(&t.operations));
                self.payload(&Value::ReasonObjectSnapshot(t.snapshot.clone()));
            }
            _ => {}
        }
    }

    fn slots(&mut self, values: &[Value]) {
        self.add(SLOT.saturating_mul(values.len() as u64));
        for value in values {
            self.payload(value);
        }
    }

    fn finish(mut self) -> u64 {
        while let Some(value) = self.containers.pop() {
            self.add(HEADER);
            match value {
                Value::Collection(c) => {
                    self.add(crate::collection::Collection::index_bytes(c.borrow().len()));
                    self.payload(&Value::Rows(c.borrow().rows.clone()));
                }
                Value::Rows(rows) => {
                    self.add(SLOT * rows.len() as u64);
                    for v in rows.iter().flatten() {
                        self.payload(v);
                    }
                }
                Value::MapEntry(a) | Value::Array(a) => self.slots(&a.borrow()),
                Value::ArrayBuilder(b) => {
                    self.slots(b.borrow().items.as_deref().unwrap_or_default())
                }
                Value::Struct(s) => {
                    self.add(s.type_name.len() as u64);
                    for (key, field) in s.fields.borrow().iter() {
                        self.add(SLOT + key.len() as u64);
                        self.payload(field);
                    }
                }
                _ => unreachable!(),
            }
        }
        self.bytes
    }
}

pub(crate) fn exceeded(limit: u64) -> RuntimeError {
    RuntimeError::new(
        "RT-BUDGET-003",
        format!("max_managed_bytes exceeded ({limit})"),
    )
}

impl Vm<'_> {
    #[inline]
    pub(super) fn check_memory(&self, result: Option<&Value>) -> Result<(), RuntimeError> {
        if let Some(limit) = self.budget.memory_limit {
            let live = self.live_bytes(result);
            if live > limit {
                return Err(exceeded(limit));
            }
            self.budget.peak.set(live.max(self.budget.peak.get()));
        }
        Ok(())
    }

    pub(super) fn reserve_edit(&self, extra: u64) -> Result<(), RuntimeError> {
        if let Some(limit) = self.budget.memory_limit {
            let peak = self.live_bytes(None).saturating_add(extra);
            if peak > limit {
                return Err(exceeded(limit));
            }
            self.budget.peak.set(peak.max(self.budget.peak.get()));
        }
        Ok(())
    }

    pub(super) fn reserve_collection(&self, map: bool, n: usize) -> Result<(), RuntimeError> {
        let row = SLOT + if map { HEADER + 2 * SLOT } else { 0 };
        let needed = (2 * HEADER + SLOT)
            .saturating_add(row.saturating_mul(n as u64))
            .saturating_add(crate::collection::Collection::index_bytes(n));
        self.reserve_edit(needed)
    }

    pub(super) fn prepare_tensor_budget(&self) {
        if let Some(limit) = self.budget.memory_limit {
            let other = self
                .live_bytes(None)
                .saturating_sub(self.tensors.borrow().managed_bytes());
            self.tensors
                .borrow_mut()
                .set_managed_limit(Some(limit.saturating_sub(other)));
        }
    }

    pub(super) fn sequence_limit(&self) -> usize {
        let Some(limit) = self.budget.memory_limit else {
            return self.max_sequence_elements;
        };
        let remaining = limit
            .saturating_sub(self.live_bytes(None))
            .saturating_sub(HEADER + SLOT);
        self.max_sequence_elements
            .min(usize::try_from(remaining / SLOT).unwrap_or(usize::MAX))
    }

    // Rebuild from actual roots after restoring a checkpoint. Never persist
    // allocation identities, cached charges, or Rust reference counts.
    pub(super) fn initialize_ledger(&self) {
        let Some(shared) = &self.budget.ledger else {
            return;
        };
        let mut l = shared.borrow_mut();
        *l = Default::default();
        for v in self
            .active_calculations
            .borrow()
            .iter()
            .chain(self.reason_objects.borrow().values())
            .chain(self.reasoning_bindings.values())
        {
            l.slot(v, true);
        }
        l.snapshot_bytes = self
            .loop_frames
            .borrow()
            .values()
            .flatten()
            .map(|(_, v)| encoded(v))
            .sum();
    }

    fn live_bytes(&self, result: Option<&Value>) -> u64 {
        let mut l = self.budget.ledger.as_ref().unwrap().borrow_mut();
        if l.cyclic {
            return self.scan_live_bytes(result);
        }
        l.result(result);
        let events = self.console_events.borrow();
        for event in &events[l.console_len..] {
            l.console_bytes += encoded(event);
        }
        l.console_len = events.len();
        let file = self.trace_file.borrow();
        let graph = if file.as_ref().is_some_and(|f| f.graph.is_some()) {
            crate::causal::disk_graph::CACHE_BYTES
        } else {
            0
        };
        let trace = self
            .trace_bytes
            .get()
            .saturating_sub(self.shared_trace_bytes.get())
            .saturating_sub(file.as_ref().map_or(0, |s| s.released));
        let live = l.bytes
            + l.console_bytes
            + l.snapshot_bytes
            + self.budget.frame_bytes.get()
            + if result.is_some() { SLOT } else { 0 }
            + self.tensors.borrow().managed_bytes()
            + graph
            + trace as u64
            + 16 * self.semantic_indices.borrow().len() as u64
            + self
                .trace_states
                .borrow()
                .iter()
                .flatten()
                .map(|s| s.managed_bytes())
                .sum::<u64>()
            + self.reason_structure.borrow().managed_bytes();
        if self.budget.verify_memory {
            assert_eq!(
                live,
                self.scan_live_bytes(result),
                "managed byte ledger diverged at instruction {}",
                self.vm_instruction_count.get()
            );
        }
        live
    }

    fn scan_live_bytes(&self, result: Option<&Value>) -> u64 {
        let mut storage = Storage::default();
        storage.add(self.budget.frame_bytes.get());
        for frame in self.active_frames.borrow().iter() {
            let frame = frame.borrow();
            storage.add(frame.storage_bytes());
            for value in frame.values() {
                storage.payload(value);
            }
        }
        storage.slots(&self.active_calculations.borrow());
        storage.slots(&self.temporary_roots.borrow());
        for value in self
            .reason_objects
            .borrow()
            .values()
            .chain(self.reasoning_bindings.values())
        {
            storage.add(SLOT);
            storage.payload(value);
        }
        if let Some(value) = result {
            storage.add(SLOT);
            storage.payload(value);
        }
        storage.add(self.tensors.borrow().scan_managed_bytes());
        if self
            .trace_file
            .borrow()
            .as_ref()
            .is_some_and(|f| f.graph.is_some())
        {
            storage.add(crate::causal::disk_graph::CACHE_BYTES);
        }
        storage.add(
            self.trace_bytes
                .get()
                .saturating_sub(self.shared_trace_bytes.get())
                .saturating_sub(self.trace_file.borrow().as_ref().map_or(0, |s| s.released))
                as u64,
        );
        // Semantic event position and payload index.
        storage.add(16 * self.semantic_indices.borrow().len() as u64);
        for state in self.trace_states.borrow().iter().flatten() {
            storage.add(state.scan_managed_bytes());
        }
        for frames in self.loop_frames.borrow().values() {
            for (_, snapshot) in frames {
                storage.add(encoded(snapshot));
            }
        }
        for event in self.console_events.borrow().iter() {
            storage.add(encoded(event));
        }
        storage.add(self.reason_structure.borrow().scan_managed_bytes());
        storage.finish()
    }
}
