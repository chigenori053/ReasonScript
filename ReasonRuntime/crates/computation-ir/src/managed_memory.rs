//! Deterministic live storage accounting. Never use allocator capacity,
//! reference counts or addresses as byte costs. Identity is only for dedup.
use super::{ByteCounter, RuntimeError, Value, Vm};
use std::collections::HashSet;
use std::rc::Rc;

pub(crate) const SLOT: u64 = 32;
const HEADER: u64 = 24;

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
            Value::Array(a) if self.first(a) => self.containers.push(value.clone()),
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
                Value::Array(a) => self.slots(&a.borrow()),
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

    fn live_bytes(&self, result: Option<&Value>) -> u64 {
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
        storage.add(self.tensors.borrow().managed_bytes());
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
            storage.add(state.managed_bytes());
        }
        for frames in self.loop_frames.borrow().values() {
            for (_, snapshot) in frames {
                storage.add(encoded(snapshot));
            }
        }
        for event in self.console_events.borrow().iter() {
            storage.add(encoded(event));
        }
        storage.add(self.reason_structure.borrow().managed_bytes());
        storage.finish()
    }
}
