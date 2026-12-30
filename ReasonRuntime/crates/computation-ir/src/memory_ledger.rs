//! Count incoming live edges, independently of Rust's Rc temporaries. Walk
//! children only on zero-to-one and one-to-zero transitions. All references
//! are removed while the corresponding Value still owns its allocation.
use super::{encoded, Value, HEADER, SLOT};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};

pub(crate) type Shared = Rc<RefCell<Ledger>>;
type Id = *const ();
fn id<T: ?Sized>(v: &Rc<T>) -> Id {
    Rc::as_ptr(v).cast()
}

#[derive(Default)]
pub(crate) struct Ledger {
    refs: HashMap<Id, usize>,
    pub(in crate::vm) bytes: u64,
    // Keep the last checked expression alive until it is either rooted or
    // superseded. This avoids scanning an array again on assignment.
    result: Option<Value>,
    pub(in crate::vm) cyclic: bool,
    pub(in crate::vm) console_len: usize,
    pub(in crate::vm) console_bytes: u64,
    pub(in crate::vm) snapshot_bytes: u64,
    #[cfg(test)]
    pub(in crate::vm) visits: usize,
}

impl Ledger {
    pub(crate) fn adjust(&mut self, n: u64, add: bool) {
        if self.cyclic {
            return;
        }
        if add {
            self.bytes += n
        } else {
            self.bytes -= n
        }
    }
    fn edge(&mut self, key: Id, add: bool) -> bool {
        if add {
            let count = self.refs.entry(key).or_default();
            *count += 1;
            *count == 1
        } else {
            let count = self.refs.get_mut(&key).expect("unregistered managed edge");
            *count -= 1;
            if *count != 0 {
                return false;
            }
            self.refs.remove(&key);
            true
        }
    }
    fn text(&mut self, s: &Rc<str>, add: bool) {
        if self.edge(id(s), add) {
            self.adjust(HEADER + s.len() as u64, add)
        }
    }
    fn visit(&mut self, mut v: &Value, add: bool, pending: &mut Vec<Value>) {
        #[cfg(test)]
        {
            self.visits += 1;
        }
        while let Value::Optional(Some(inner)) = v {
            self.adjust(SLOT, add);
            v = inner;
        }
        match v {
            Value::String(s) | Value::Tensor(s) => self.text(s, add),
            Value::Enum {
                enum_name,
                variant_name,
            } => {
                self.text(enum_name, add);
                self.text(variant_name, add);
            }
            Value::Json(j) if self.edge(id(j), add) => {
                self.adjust(HEADER + encoded(j.as_ref()), add)
            }
            Value::ReasonObject(o) if self.edge(id(o), add) => {
                self.adjust(encoded(&*o.object.borrow()), add)
            }
            Value::ReasonObjectSnapshot(s) if self.edge(id(s), add) => {
                self.adjust(encoded(&s.object), add);
                self.visit(&Value::ReasonObject(s.owner.clone()), add, pending);
            }
            Value::ReasonTransaction(t) if self.edge(id(t), add) => {
                let t = t.borrow();
                self.adjust(encoded(&t.operations), add);
                self.visit(
                    &Value::ReasonObjectSnapshot(t.snapshot.clone()),
                    add,
                    pending,
                );
            }
            _ if container(v).is_some_and(|key| self.edge(key, add)) => pending.push(v.clone()),
            _ => {}
        }
    }
    pub(crate) fn payload(&mut self, v: &Value, add: bool) {
        if self.cyclic {
            return;
        }
        let mut pending = Vec::new();
        self.visit(v, add, &mut pending);
        while let Some(v) = pending.pop() {
            self.adjust(HEADER, add);
            if let Value::Collection(c) = &v {
                self.adjust(
                    crate::collection::Collection::index_bytes(c.borrow().len()),
                    add,
                );
                self.visit(&Value::Rows(c.borrow().rows.clone()), add, &mut pending);
                continue;
            }
            if let Value::Rows(rows) = &v {
                self.adjust(SLOT * rows.len() as u64, add);
                for child in rows.iter().flatten() {
                    self.visit(child, add, &mut pending);
                }
                continue;
            }
            if let Value::Struct(s) = &v {
                self.adjust(s.type_name.len() as u64, add);
            }
            children(&v, |key, child| {
                self.adjust(SLOT + key.len() as u64, add);
                self.visit(child, add, &mut pending);
            });
        }
    }
    pub(crate) fn replace(&mut self, old: Option<&Value>, new: Option<&Value>) {
        if let Some(v) = new {
            self.payload(v, true);
        }
        if let Some(v) = old {
            self.payload(v, false);
        }
    }
    pub(in crate::vm) fn result(&mut self, result: Option<&Value>) {
        let old = self.result.take();
        self.replace(old.as_ref(), result);
        self.result = result.cloned();
    }
    pub(in crate::vm) fn slot(&mut self, v: &Value, add: bool) {
        self.adjust(SLOT, add);
        self.payload(v, add);
    }
    pub(in crate::vm) fn collection_row(
        &mut self,
        row: &Value,
        add: bool,
        before: usize,
        after: &Rc<Vec<Option<Value>>>,
        shared: Option<Value>,
    ) {
        if self.cyclic {
            return;
        }
        self.adjust(crate::collection::Collection::index_bytes(1), add);
        if let Some(old) = shared {
            self.replace(Some(&old), Some(&Value::Rows(after.clone())));
        } else {
            self.adjust(SLOT * before.abs_diff(after.len()) as u64, add);
            self.payload(row, add);
        }
    }

    pub(in crate::vm) fn mutation(&mut self, owner: &Value, old: &Value, new: &Value) {
        // Only an installed back edge can make simple edge counts insufficient.
        // In that exceptional case use tracing for the rest of this invocation.
        if reaches(new, container(owner).unwrap()) {
            self.cyclic = true;
            self.refs.clear();
            self.result = None;
        } else {
            self.replace(Some(old), Some(new));
        }
    }
}

fn container(mut v: &Value) -> Option<Id> {
    while let Value::Optional(Some(inner)) = v {
        v = inner
    }
    match v {
        Value::Rows(rows) => Some(id(rows)),
        Value::Collection(c) => Some(id(c)),
        Value::MapEntry(a) | Value::Array(a) => Some(id(a)),
        Value::ArrayBuilder(a) => Some(id(a)),
        Value::Struct(s) => Some(id(s)),
        _ => None,
    }
}
fn children(mut v: &Value, mut f: impl FnMut(&str, &Value)) {
    while let Value::Optional(Some(inner)) = v {
        v = inner
    }
    match v {
        Value::Collection(c) => {
            for child in c.borrow().live() {
                f("", child)
            }
        }
        Value::Rows(rows) => {
            for child in rows.iter().flatten() {
                f("", child)
            }
        }
        Value::MapEntry(a) | Value::Array(a) => {
            for child in a.borrow().iter() {
                f("", child)
            }
        }
        Value::ArrayBuilder(b) => {
            if let Some(items) = &b.borrow().items {
                for child in items {
                    f("", child)
                }
            }
        }
        Value::Struct(s) => {
            for (k, child) in s.fields.borrow().iter() {
                f(k, child)
            }
        }
        _ => unreachable!(),
    }
}
pub(in crate::vm) fn references(value: &Value, owner: &Value) -> bool {
    reaches(value, container(owner).unwrap())
}

fn reaches(value: &Value, target: Id) -> bool {
    if container(value).is_none() {
        return false;
    }
    let mut seen = HashSet::new();
    let mut pending = vec![value.clone()];
    while let Some(v) = pending.pop() {
        let key = container(&v).unwrap();
        if key == target {
            return true;
        }
        if seen.insert(key) {
            children(&v, |_, child| {
                if container(child).is_some() {
                    pending.push(child.clone())
                }
            });
        }
    }
    false
}

// Only transactions and their owners can change inside a native RUO call.
pub(in crate::vm) fn transaction_bytes(values: &[Value]) -> u64 {
    values
        .iter()
        .find_map(|v| {
            if let Value::ReasonTransaction(t) = v {
                let t = t.borrow();
                let n = encoded(&t.operations) + encoded(&*t.snapshot.owner.object.borrow());
                Some(n)
            } else {
                None
            }
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_elements_are_not_visited_on_alias_or_scalar_writes() {
        let mut ledger = Ledger::default();
        let values = Rc::new(RefCell::new(vec![Value::Int(0); 50_000]));
        let array = Value::Array(values.clone());
        ledger.slot(&array, true);
        let first = ledger.visits;
        for i in 0..600 {
            ledger.slot(&array, true);
            let v = Value::Int(i as i64);
            ledger.mutation(&array, &values.borrow()[i], &v);
            values.borrow_mut()[i] = v;
            ledger.slot(&array, false);
        }
        assert_eq!(first, 50_001);
        assert_eq!(ledger.visits - first, 4 * 600);
        assert_eq!(ledger.bytes, HEADER + 50_001 * SLOT);
        ledger.slot(&array, false);
        assert_eq!(ledger.bytes, 0);
        assert!(ledger.refs.is_empty());
    }

    #[test]
    fn nested_optional_aliases_release_only_the_last_edge() {
        let mut ledger = Ledger::default();
        let item = Value::String("日本語".into());
        let opt = Value::Optional(Some(Box::new(item.clone())));
        let values = Rc::new(RefCell::new(vec![opt.clone(), item.clone()]));
        let array = Value::Array(values.clone());
        ledger.slot(&array, true);
        ledger.slot(&item, true);
        assert_eq!(ledger.bytes, 2 * HEADER + 5 * SLOT + 9);
        ledger.mutation(&array, &opt, &Value::Null);
        values.borrow_mut()[0] = Value::Null;
        assert_eq!(ledger.bytes, 2 * HEADER + 4 * SLOT + 9);
        ledger.slot(&array, false);
        assert_eq!(ledger.bytes, HEADER + SLOT + 9);
        ledger.slot(&item, false);
        assert_eq!(ledger.bytes, 0);
    }

    #[test]
    fn only_a_back_edge_requires_cycle_fallback() {
        let mut ledger = Ledger::default();
        let items = Rc::new(RefCell::new(vec![Value::Null]));
        let array = Value::Array(items.clone());
        let parent = Value::Array(Rc::new(RefCell::new(vec![array.clone()])));
        ledger.slot(&parent, true);
        assert!(!ledger.cyclic);
        ledger.mutation(&array, &Value::Null, &parent);
        assert!(ledger.cyclic);
    }
}
