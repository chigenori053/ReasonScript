//! Private IR routines for unordered containers. The VM only needs existing
//! array, comparison and branch operations. No compiler state enters the host.
use super::{collections::index, Typed};
use serde_json::{json, Value};
use std::{cell::RefCell, collections::BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
pub(super) enum Helper {
    Pair,
    UniqueKeys,
    UniqueItems,
    SameItems,
}

#[derive(Default)]
pub(super) struct Helpers(RefCell<BTreeSet<Helper>>);
impl Helpers {
    pub fn call(&self, kind: Helper, args: Vec<Value>) -> Value {
        self.0.borrow_mut().insert(kind);
        json!({"op":"call_function","name":kind.name(),"arguments":args})
    }
    pub fn emit(&self, functions: &mut Vec<Value>) {
        functions.extend(self.0.borrow().iter().map(|kind| kind.function()));
    }
}

fn local(name: &str) -> Value {
    json!({"op":"local","name":name})
}
fn length(name: &str) -> Value {
    json!({"op":"member","object":local(name),"member":"length"})
}
fn assign(name: &str, expr: Value) -> Value {
    json!({"op":"assign","target":name,"expr":expr})
}
fn increment(name: &str) -> Value {
    assign(
        name,
        json!({"op":"binary","operator":"Add","left":local(name),"right":Typed::int(1).ir}),
    )
}

impl Helper {
    fn name(self) -> &'static str {
        // The extra namespace component cannot collide with a source identifier.
        match self {
            Self::Pair => "__native.collections::pair",
            Self::UniqueKeys => "__native.collections::keys",
            Self::UniqueItems => "__native.collections::items",
            Self::SameItems => "__native.collections::same",
        }
    }

    fn function(self) -> Value {
        let id = format!("fn.{}", self.name());
        let label = |key: &str| format!("{id}.{key}");
        let jump = |to: &str| json!({"kind":"jump","target":label(to)});
        let branch = |op: &str, left: Value, right: Value, yes: &str, no: &str| {
            json!({
            "kind":"branch","condition":{"op":"comparison","operator":op,"left":left,"right":right},
            "then":label(yes),"else":label(no)})
        };
        let mut blocks = vec![];
        let mut block = |key: &str, instructions: Vec<Value>, terminator: Value| {
            blocks
                .push(json!({"id":label(key),"instructions":instructions,"terminator":terminator}));
        };
        let zero = || Typed::int(0).ir;
        let item = |xs: &str, i: &str| index(local(xs), local(i));
        let mut params = vec!["xs"];
        let init = vec![assign("i", zero())];
        if self == Self::Pair {
            // Return a shared pair so index assignment updates the original map.
            params.push("key");
            block("entry", init, jump("check"));
            block(
                "check",
                vec![],
                branch("LessThan", local("i"), length("xs"), "compare", "missing"),
            );
            block(
                "compare",
                vec![],
                branch(
                    "Equal",
                    index(item("xs", "i"), zero()),
                    local("key"),
                    "found",
                    "next",
                ),
            );
            block("next", vec![increment("i")], jump("check"));
            block(
                "found",
                vec![],
                json!({"kind":"return","value":item("xs","i")}),
            );
            block(
                "missing",
                vec![],
                json!({"kind":"trap","code":"RT-INDEX-002","message":"map key not found"}),
            );
        } else {
            // For uniqueness compare each item with its prefix. For equality,
            // require equal sizes and find every left item on the right.
            let equality = self == Self::SameItems;
            let (ys, bound, found, exhausted) = if equality {
                params.push("ys");
                block(
                    "entry",
                    init,
                    branch("Equal", length("xs"), length("ys"), "outer", "fail"),
                );
                ("ys", length("ys"), "next", "fail")
            } else {
                block("entry", init, jump("outer"));
                ("xs", local("i"), "fail", "next")
            };
            block(
                "outer",
                vec![assign("j", zero())],
                branch("LessThan", local("i"), length("xs"), "inner", "done"),
            );
            block(
                "inner",
                vec![],
                branch("LessThan", local("j"), bound, "compare", exhausted),
            );
            let project = |v| {
                if self == Self::UniqueKeys {
                    index(v, zero())
                } else {
                    v
                }
            };
            block(
                "compare",
                vec![],
                branch(
                    "Equal",
                    project(item("xs", "i")),
                    project(item(ys, "j")),
                    found,
                    "advance",
                ),
            );
            block("advance", vec![increment("j")], jump("inner"));
            block("next", vec![increment("i")], jump("outer"));
            let result = if equality {
                Typed::boolean(true).ir
            } else {
                local("xs")
            };
            block("done", vec![], json!({"kind":"return","value":result}));
            let failure = if equality {
                json!({"kind":"return","value":Typed::boolean(false).ir})
            } else {
                let message = if self == Self::UniqueKeys {
                    "duplicate map key"
                } else {
                    "duplicate set element"
                };
                json!({"kind":"trap","code":"RT-COLLECTION-001","message":message})
            };
            block("fail", vec![], failure);
        }
        json!({"id":id,"parameters":params,"entry_block":label("entry"),"blocks":blocks})
    }
}
