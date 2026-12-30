//! Private IR routines for unordered containers. The VM only needs existing
//! array, comparison and branch operations. No compiler state enters the host.
use serde_json::{json, Value};
use std::{cell::RefCell, collections::BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
pub(super) enum Helper {
    Pair,
    UniqueKeys,
    UniqueItems,
    SameItems,
    Rows,
}

#[derive(Default)]
pub(super) struct Helpers(RefCell<BTreeSet<Helper>>);
impl Helpers {
    pub fn call(&self, kind: Helper, args: Vec<Value>) -> Value {
        self.0.borrow_mut().insert(kind);
        json!({"op":"call_function","native_collection":true,"name":kind.name(),"arguments":args})
    }
    pub fn emit(&self, functions: &mut Vec<Value>) {
        let used = self.0.borrow();
        if used.is_empty() {
            return;
        }
        // Both frontends link the same standard IR routines in library order.
        let library: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../../frontend/computation_ir/collection_helpers.json"
        ))
        .expect("valid collection IR library");
        functions.extend(library.into_iter().filter(|f| {
            used.iter()
                .any(|kind| f["id"] == format!("fn.{}", kind.name()))
        }));
    }
}

impl Helper {
    fn name(self) -> &'static str {
        // The extra namespace component cannot collide with a source identifier.
        match self {
            Self::Rows => "__native.collections::rows",
            Self::Pair => "__native.collections::pair",
            Self::UniqueKeys => "__native.collections::keys",
            Self::UniqueItems => "__native.collections::items",
            Self::SameItems => "__native.collections::same",
        }
    }
}
