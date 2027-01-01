//! Per-frame backing store. A link occupies a null slot in its parent.
//! Only native collection identity can create a link, never JSON equality.
//! Internal roots are frame-local and never appear on the wire.
use super::{
    encoded, identity, keyed::Scope, leaves, pointer, Identity, Json, Path, TraceState, Value,
};
use crate::vm::managed_memory::SLOT;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

// Charge the in-tree JSON null separately from the link and its path.
const NULL_BYTES: u64 = 4;
pub(super) const COLLECTION_HEADER: u64 = 24;

#[derive(Default)]
pub(super) struct Store {
    // Only clean bodies retain their index in the last durable snapshot.
    pub clean: HashMap<String, usize>,
    pub data: BTreeMap<String, Json>,
    pub links: BTreeMap<Path, String>,
    owners: HashMap<String, Identity>,
    roots: HashMap<Identity, String>,
    next: u64,
    pub bytes: u64,
}

pub(super) struct View {
    pub wire: Path,
    pub scope: Option<Scope>,
}

// Cache only collection roots. Row ordinals and map keys belong to each
// write, so moving between rows never adds retained paths. Weak references
// in hash batches and event cursors identify the exact projection without
// retaining its buffers.
pub(super) struct Projection {
    root: String,
    ancestors: BTreeSet<String>,
    pub views: Vec<View>,
    pub pointers: Vec<String>,
}

// Most recently used last. The hash batches move with their collection
// and are released on eviction. Uncached projections use separate scratch.
const MAX_COLLECTIONS: usize = 4;

#[derive(Default)]
pub(super) struct Projections {
    entries: Vec<(Arc<Projection>, leaves::Cache)>,
}

impl Projections {
    fn get(&mut self, root: &str) -> Option<Arc<Projection>> {
        let i = self.entries.iter().rposition(|(p, _)| p.root == root)?;
        self.entries[i..].rotate_left(1);
        Some(self.entries.last().unwrap().0.clone())
    }

    fn insert(&mut self, p: Arc<Projection>) {
        if self.entries.len() == MAX_COLLECTIONS {
            self.entries.remove(0);
        }
        self.entries.push((p, leaves::Cache::default()));
    }

    fn invalidate(&mut self, root: &str, binding: bool) {
        self.entries
            .retain(|(p, _)| !(binding && p.root == root) && !p.ancestors.contains(root));
    }

    #[cfg(test)]
    pub(super) fn latest(&self) -> Option<&Arc<Projection>> {
        self.entries.last().map(|(p, _)| p)
    }
}

pub(super) enum Views {
    Owned(Vec<View>),
    Cached(Arc<Projection>),
}

impl std::ops::Deref for Views {
    type Target = [View];

    fn deref(&self) -> &[View] {
        match self {
            Self::Owned(views) => views,
            Self::Cached(projection) => &projection.views,
        }
    }
}

fn fits(views: &[View]) -> bool {
    // Bound both string storage and vector capacity, including deep paths.
    let mut bytes = 0;
    for view in views {
        let mut account = |path: &Path| {
            bytes += path.capacity() * std::mem::size_of::<String>();
            bytes += path.iter().map(String::capacity).sum::<usize>();
        };
        account(&view.wire);
        if let Some(scope) = &view.scope {
            account(&scope.path);
            if let Some(path) = &scope.enclosing {
                account(path);
            }
        }
        if bytes > 512 * 1024 {
            return false;
        }
    }
    true
}

pub(super) fn binding(name: &str) -> String {
    if name.starts_with('\0') {
        format!("\0{name}")
    } else {
        name.to_owned()
    }
}

pub(super) fn public(name: &str) -> &str {
    name.strip_prefix('\0').unwrap_or(name)
}

impl TraceState {
    pub(super) fn root(&self, name: &str) -> &Json {
        self.store
            .data
            .get(name)
            .unwrap_or_else(|| &self.state[name])
    }

    pub(super) fn target(&mut self, path: &[String]) -> &mut Json {
        self.store.clean.remove(&path[0]);
        let root = self
            .store
            .data
            .get_mut(&path[0])
            .or_else(|| self.state.get_mut(&path[0]))
            .expect("registered trace root");
        if path.len() == 1 {
            return root;
        }
        root.pointer_mut(&pointer(&path[1..]))
            .expect("registered trace path")
    }

    pub(super) fn collection_root(&self, owner: &Value) -> Option<Path> {
        self.store
            .roots
            .get(&identity(owner)?)
            .map(|root| vec![root.clone()])
    }

    pub(super) fn share(&mut self, value: &Value, id: Identity, path: &Path, add: bool) {
        if let Some(root) = self.store.roots.get(&id) {
            self.projections.invalidate(root, true);
        }
        if add {
            let row = self.target(path).take();
            let root = if let Some(root) = self.store.roots.get(&id) {
                let root = root.clone();
                if let Some((state, changes)) = self.charges.get() {
                    self.charges
                        .set(Some((state + NULL_BYTES - encoded(&row), changes)));
                }
                root
            } else {
                // Fixed width keeps path charges independent of binding order
                // and checkpoint reconstruction. No VM address is serialized.
                self.store.next += 1;
                let root = format!("\0{:016x}", self.store.next);
                self.store.roots.insert(id, root.clone());
                self.store.owners.insert(root.clone(), id);
                self.store.data.insert(root.clone(), row);
                self.store.bytes += COLLECTION_HEADER;
                if let Some((state, changes)) = self.charges.get() {
                    self.charges.set(Some((state + NULL_BYTES, changes)));
                }
                self.register_children(value, &vec![root.clone()], true);
                root
            };
            self.store.bytes += SLOT + encoded(path);
            self.store.links.insert(path.clone(), root);
        } else {
            let root = self.store.links.remove(path).expect("registered link");
            self.store.bytes -= SLOT + encoded(path);
            let storage = vec![root.clone()];
            let row = if self.aliases.contains_key(&id) {
                let row = self.dense_at(&storage).into_owned();
                if let Some((state, changes)) = self.charges.get() {
                    self.charges
                        .set(Some((state + encoded(&row) - NULL_BYTES, changes)));
                }
                row
            } else {
                self.register_children(value, &storage, false);
                self.store.roots.remove(&id);
                self.store.owners.remove(&root);
                self.store.bytes -= COLLECTION_HEADER;
                if let Some((state, changes)) = self.charges.get() {
                    self.charges.set(Some((state - NULL_BYTES, changes)));
                }
                if let Some(journal) = self.journals.remove(&root) {
                    self.journal_bytes -= journal.bytes();
                }
                self.store.clean.remove(&root);
                self.store.data.remove(&root).unwrap()
            };
            *self.target(path) = row;
        }
    }

    // Walk outward through parent links. Materialize path names, never the
    // shared JSON payload, for edits visible through several bindings.
    fn project(&self, path: &[String], views: &mut Vec<View>, ancestors: &mut BTreeSet<String>) {
        let mut wire = self.wire_path(path);
        let scope = self.scope(path);
        if let Some(owner) = self.store.owners.get(&path[0]) {
            if path.len() > 1 {
                ancestors.insert(path[0].clone());
            }
            let start = views.len();
            for parent in &self.aliases[owner] {
                self.project(parent, views, ancestors);
            }
            for view in &mut views[start..] {
                view.wire.extend_from_slice(&wire[1..]);
                if let (Some(prefix), Some(local)) = (&mut view.scope, &scope) {
                    if prefix.direct() {
                        prefix.path.extend_from_slice(&local.path[1..]);
                        prefix.enclosing = local.enclosing.clone();
                    }
                }
            }
        } else {
            let mut scope = scope;
            if wire[0].starts_with('\0') {
                wire[0].remove(0);
                if let Some(s) = &mut scope {
                    s.path[0].remove(0);
                }
            }
            views.push(View { wire, scope });
        }
    }

    pub(super) fn views(&mut self, path: &[String]) -> Views {
        if path.len() == 1 {
            if let Some(projection) = self.projections.get(&path[0]) {
                return Views::Cached(projection);
            }
        }
        let mut views = Vec::new();
        let mut ancestors = BTreeSet::new();
        self.project(path, &mut views, &mut ancestors);
        #[cfg(test)]
        if views.len() > 1 {
            super::PROJECTIONS.with(|count| count.set(count.get() + 1));
            super::PATH_SORTS.with(|count| count.set(count.get() + 1));
        }
        views.sort_by(|a, b| a.wire.cmp(&b.wire));
        // Two links can share an enclosing ordinary array. Its before/after
        // hash covers both edits together, so apply that contribution once.
        let mut seen = BTreeSet::new();
        for view in &mut views {
            if let Some(scope) = &mut view.scope {
                if !scope.direct() && !seen.insert(scope.path.clone()) {
                    scope.skip = true;
                }
            }
        }
        // Deeper mutable subtrees can change their keyed array scope.
        if (2..=2048).contains(&views.len())
            && path.len() == 1
            && self.store.data.contains_key(&path[0])
            && ancestors.len() <= 2048
            && fits(&views)
        {
            let pointers = views.iter().map(|v| pointer(&v.wire)).collect();
            let projection = Arc::new(Projection {
                root: path[0].clone(),
                ancestors,
                views,
                pointers,
            });
            self.projections.insert(projection.clone());
            return Views::Cached(projection);
        }
        Views::Owned(views)
    }

    pub(super) fn invalidate_rows(&mut self, root: &Path) {
        // The collection's own path is independent of its row ordinals.
        self.projections.invalidate(&root[0], false);
    }

    pub(super) fn hash_cache(&self, views: &Views) -> &leaves::Cache {
        if let Views::Cached(p) = views {
            if let Some((_, cache)) = self
                .projections
                .entries
                .last()
                .filter(|(current, _)| Arc::ptr_eq(current, p))
            {
                return cache;
            }
        }
        &self.leaf_cache
    }

    pub(super) fn relocate(&mut self, value: &Value, old: &Path, ordinal: usize) {
        if let Some(id) = identity(value) {
            let paths = self.aliases.get_mut(&id).expect("registered row");
            let mut new = old.clone();
            new[1] = ordinal.to_string();
            paths.remove(old);
            paths.insert(new.clone());
            if matches!(value, Value::Collection(_)) {
                let root = self.store.links.remove(old).expect("registered child");
                self.store.bytes = self.store.bytes - encoded(old) + encoded(&new);
                self.store.links.insert(new, root);
                return;
            }
        }
        Self::visit_children(value, old, |item, child| {
            self.relocate(item, child, ordinal)
        });
    }

    pub(super) fn matches_dense(&self, saved: &BTreeMap<String, Json>) -> bool {
        saved.len() == self.state.len()
            && self.state.keys().all(|name| {
                saved
                    .get(public(name))
                    .is_some_and(|value| value == self.dense_at(&vec![name.clone()]).as_ref())
            })
    }

    pub(super) fn expanded(&self) -> BTreeMap<String, Json> {
        self.state
            .keys()
            .map(|name| {
                (
                    public(name).to_owned(),
                    self.dense_at(&vec![name.clone()]).into_owned(),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::Collection;
    use crate::vm::ExecutionControl;
    use std::{cell::RefCell, rc::Rc};

    #[test]
    fn eviction_and_rebinding_keep_unrelated_projections() {
        let mut state = TraceState::default();
        let mut owners = Vec::new();
        let mut roots = Vec::new();
        for i in 0..5 {
            let set = Collection::build(false, &[], || Ok(())).unwrap();
            let owner = Value::Collection(Rc::new(RefCell::new(set)));
            state.assign(&format!("s{i}"), None, &owner);
            state.assign(&format!("a{i}"), None, &owner);
            roots.push(state.collection_root(&owner).unwrap());
            owners.push(owner);
        }
        let mut weak = Vec::new();
        for root in &roots[..4] {
            let Views::Cached(p) = state.views(root) else {
                unreachable!()
            };
            weak.push(Arc::downgrade(&p));
        }
        state.views(&roots[0]);
        state.views(&roots[4]);
        assert_eq!(state.projections.entries.len(), 4);
        assert!(weak[1].upgrade().is_none());
        assert!(weak[0].upgrade().is_some());
        state.assign("a0", Some(&owners[0]), &owners[2]);
        assert!(weak[0].upgrade().is_none());
        assert!(weak[2].upgrade().is_none());
        assert!(weak[3].upgrade().is_some());
        for i in 0..1024 {
            state.views(&roots[i % 5]);
            assert!(state.projections.entries.len() <= 4);
        }
    }

    #[test]
    fn projections_are_bounded_and_do_not_pin_old_paths() {
        fn assert_send<T: Send>() {}
        assert_send::<TraceState>();
        let mut map = Collection::build(true, &[], || Ok(())).unwrap();
        let rows: Vec<_> = (0..128)
            .map(|i| map.append(&Value::Int(i), Some(&Value::Int(i))).unwrap())
            .collect();
        let owner = Value::Collection(Rc::new(RefCell::new(map)));
        let mut trace = TraceState::new([("a", &owner), ("b", &owner)]);
        let root = trace.collection_root(&owner).unwrap();
        let Views::Cached(p) = trace.views(&root) else {
            panic!("missing projection")
        };
        let previous = Arc::downgrade(&p);
        drop(p);
        for i in 0..1024 {
            let row = &rows[i % rows.len()];
            let Value::MapEntry(pair) = row else {
                unreachable!()
            };
            let new = Value::Int(-(i as i64) - 1);
            let old = std::mem::replace(&mut pair.borrow_mut()[1], new.clone());
            trace.mutation(row, &["1".into()], Some(&old), &new);
            assert_eq!(
                previous.as_ptr(),
                Arc::as_ptr(trace.projections.latest().unwrap())
            );
        }
        assert_eq!(
            trace.hash(),
            TraceState::new([("a", &owner), ("b", &owner)]).hash()
        );
        trace.assign("b", Some(&owner), &Value::Null);
        assert!(previous.upgrade().is_none());
        let empty = Collection::build(true, &[], || Ok(())).unwrap();
        let owner = Value::Collection(Rc::new(RefCell::new(empty)));
        let mut trace = TraceState::new([("a", &owner)]);
        let root = trace.collection_root(&owner).unwrap();
        let long = "x".repeat(512 * 1024);
        trace.assign(&long, None, &owner);
        assert!(matches!(trace.views(&root), Views::Owned(_)));
        assert!(trace.projections.latest().is_none());
    }

    #[test]
    fn sparse_aliases_share_one_body_until_the_last_reference_is_rebound() {
        let values: Vec<_> = (0..16).map(Value::Int).collect();
        let make = || {
            Rc::new(RefCell::new(
                Collection::build(false, &values, || Ok(())).unwrap(),
            ))
        };
        let c = make();
        let x = Value::Collection(c.clone());
        let equal = Value::Collection(make());
        let mut trace = TraceState::with_hash([("x", &x), ("y", &x), ("other", &equal)], true);
        assert_eq!(trace.store.data.len(), 2);
        trace.managed_bytes();
        trace
            .collection_remove(&x, 0, &ExecutionControl::default())
            .unwrap();
        c.borrow_mut().remove(0).unwrap();
        let wrapper = Value::Array(Rc::new(RefCell::new(vec![x.clone(), x.clone()])));
        trace.assign("a", None, &wrapper);
        assert_eq!(trace.store.links.len(), 5);
        assert_eq!(trace.sparse.len(), 1);
        assert_eq!(trace.store.data.len(), 2);
        assert_eq!(trace.checkpoint()["a"][0], trace.checkpoint()["y"]);
        assert_ne!(trace.checkpoint()["x"], trace.checkpoint()["other"]);
        assert_eq!(trace.managed_bytes(), trace.scan_managed_bytes());
        for name in ["x", "y"] {
            trace.assign(name, Some(&x), &equal);
        }
        assert_eq!(trace.sparse.len(), 1);
        trace.assign("a", Some(&wrapper), &Value::Null);
        assert!(trace.sparse.is_empty());
        assert_eq!(trace.store.data.len(), 1);
        for name in ["x", "y", "other"] {
            trace.assign(name, Some(&equal), &Value::Null);
        }
        assert!(trace.store.links.is_empty() && trace.store.data.is_empty());
        assert!(trace.store.owners.is_empty() && trace.store.roots.is_empty());
        assert!(trace.aliases.is_empty());
        assert_eq!((trace.slot_bytes, trace.store.bytes), (0, 0));
        assert_eq!(trace.managed_bytes(), trace.scan_managed_bytes());
    }

    #[test]
    fn alias_assignment_reuses_dense_rows_without_revisiting_vm_entries() {
        let mut c = Collection::build(true, &[], || Ok(())).unwrap();
        let Value::MapEntry(pair) = c.append(&Value::Int(1), Some(&Value::Int(7))).unwrap() else {
            unreachable!()
        };
        let owner = Value::Collection(Rc::new(RefCell::new(c)));
        let mut trace = TraceState::new([("first", &owner)]);
        let _guard = pair.borrow_mut();
        trace.assign("second", None, &owner);
        assert_eq!(trace.store.data.len(), 1);
        assert_eq!(trace.checkpoint()["second"], serde_json::json!([[1, 7]]));
        assert_eq!(
            trace.aliases[&identity(&Value::MapEntry(pair.clone())).unwrap()].len(),
            1
        );
    }
}
