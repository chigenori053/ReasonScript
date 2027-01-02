//! Local reuse, constant branches and reachability on the lowered graph.
use super::Block;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

// Include index temporaries, array elements and nested call arguments.
fn reads(expr: &Value, used: &mut HashSet<String>) -> bool {
    if expr["op"] == "local" {
        used.insert(expr["name"].as_str().unwrap().to_owned());
    }
    let mut call = matches!(
        expr["op"].as_str(),
        Some(
            "call_function"
                | "call_array_builder"
                | "call_tensor"
                | "call_optimizer"
                | "call_foundation"
                | "call_relation"
        )
    );
    for field in [
        "value",
        "operand",
        "argument",
        "left",
        "right",
        "collection",
        "index",
        "object",
        "item",
        "builder",
    ] {
        if let Some(child) = expr.get(field) {
            call |= reads(child, used);
        }
    }
    for field in ["arguments", "elements"] {
        if let Some(items) = expr[field].as_array() {
            for item in items {
                call |= reads(item, used);
            }
        }
    }
    if let Some(fields) = expr["fields"].as_object() {
        for field in fields.values() {
            call |= reads(field, used);
        }
    }
    call
}

// Never turn two mutable allocations into aliases.
fn reusable(expr: &Value) -> bool {
    match expr["op"].as_str() {
        Some("const" | "local" | "optional_none" | "enum_value") => true,
        Some("optional_some") => reusable(&expr["value"]),
        Some("call_cast") => reusable(&expr["argument"]),
        Some("unary") => reusable(&expr["operand"]),
        Some("binary" | "logical" | "comparison") => {
            reusable(&expr["left"]) && reusable(&expr["right"])
        }
        Some("index") => reusable(&expr["collection"]) && reusable(&expr["index"]),
        Some("member") => reusable(&expr["object"]),
        _ => false,
    }
}

fn simplify(block: &mut Block) {
    let mut available = HashMap::<Value, (String, HashSet<String>)>::new();
    for inst in &mut block.instructions {
        if inst["op"] != "assign" {
            if matches!(
                inst["op"].as_str(),
                Some("field_assign" | "index_assign" | "expr")
            ) {
                available.clear();
            }
            continue;
        }
        let target = inst["target"].as_str().unwrap().to_owned();
        let mut names = HashSet::new();
        if reads(&inst["expr"], &mut names) {
            available.clear();
            continue;
        }
        available.retain(|_, (cached, deps)| *cached != target && !deps.contains(&target));
        if !reusable(&inst["expr"]) {
            continue;
        }
        if let Some((prev, _)) = available.get(&inst["expr"]) {
            inst["expr"] = json!({"op":"local","name":prev});
        } else if !names.contains(&target) {
            available.insert(inst["expr"].clone(), (target, names));
        }
    }
    let term = &mut block.terminator;
    if term["kind"] == "branch" {
        if let Some(condition) = term["condition"]["value"].as_bool() {
            *term = json!({"kind":"jump","target":term[if condition {"then"}else{"else"}]});
        }
    }
}

fn total(expr: &Value) -> bool {
    match expr["op"].as_str() {
        Some("const" | "local" | "optional_none" | "enum_value") => true,
        Some("optional_some") => reusable(&expr["value"]),
        Some("unary") => expr["operator"] == "Not" && total(&expr["operand"]),
        Some("comparison" | "logical") => total(&expr["left"]) && total(&expr["right"]),
        _ => false,
    }
}

fn block_reads(block: &Block, used: &mut HashSet<String>) {
    for inst in &block.instructions {
        if let Some(counter) = inst["counter"].as_str() {
            used.insert(counter.to_owned());
        }
        for field in ["expr", "object", "collection", "index"] {
            reads(&inst[field], used);
        }
    }
    reads(&block.terminator["value"], used);
    reads(&block.terminator["condition"], used);
    reads(&block.terminator["subject"], used);
    for arm in block.terminator["arms"].as_array().into_iter().flatten() {
        reads(&arm["guard"], used);
    }
}

struct Graph {
    edges: Vec<Vec<usize>>,
    incoming: Vec<Vec<usize>>,
}

impl Graph {
    fn new(blocks: &[Block]) -> Self {
        let indices: HashMap<_, _> = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id.as_str(), i))
            .collect();
        let mut edges = vec![vec![]; blocks.len()];
        let mut incoming = vec![vec![]; blocks.len()];
        for (i, block) in blocks.iter().enumerate() {
            for arm in block.terminator["arms"].as_array().into_iter().flatten() {
                let target = indices[arm["target"].as_str().unwrap()];
                edges[i].push(target);
                incoming[target].push(i);
            }
            for key in ["target", "then", "else"] {
                if let Some(id) = block.terminator[key].as_str() {
                    let target = indices[id];
                    edges[i].push(target);
                    incoming[target].push(i);
                }
            }
        }
        Self { edges, incoming }
    }

    fn region(&self, start: usize, stop: &[usize]) -> HashSet<usize> {
        let mut pending = vec![start];
        let mut seen = HashSet::new();
        while let Some(i) = pending.pop() {
            if !stop.contains(&i) && seen.insert(i) {
                pending.extend(&self.edges[i]);
            }
        }
        seen
    }

    // Move only non-trapping computations. Leave the original write in place
    // so a zero-trip loop cannot alter locals or observable trace timing.
    fn hoist(&self, blocks: &mut [Block], reachable: &HashSet<usize>) {
        let mut serial = 0;
        for (header, edges) in self.edges.iter().enumerate() {
            if blocks[header].terminator["kind"] != "branch" {
                continue;
            }
            let &[start, exit] = edges.as_slice() else {
                continue;
            };
            if !reachable.contains(&header) || self.incoming[header].len() < 2 {
                continue;
            }
            let region = self.region(start, &[header, exit]);
            let mut outside = self.incoming[header].iter().filter(|i| !region.contains(i));
            let Some(&pre) = outside.next() else { continue };
            if outside.next().is_some() || !region.iter().any(|&i| self.edges[i] == [header]) {
                continue;
            }
            let mut writes = HashMap::new();
            let mut used = HashSet::new();
            for (i, block) in blocks.iter().enumerate() {
                if !region.contains(&i) {
                    block_reads(block, &mut used);
                    continue;
                }
                for inst in &block.instructions {
                    if let Some(target) = inst["target"].as_str() {
                        *writes.entry(target.to_owned()).or_insert(0) += 1;
                    }
                }
            }
            let mut moved = Vec::new();
            for (i, block) in blocks.iter_mut().enumerate() {
                if !region.contains(&i) {
                    continue;
                }
                for inst in &mut block.instructions {
                    let Some(target) = inst["target"].as_str() else {
                        continue;
                    };
                    let expr = &inst["expr"];
                    if writes[target] != 1
                        || used.contains(target)
                        || matches!(expr["op"].as_str(), Some("local" | "const"))
                        || !total(expr)
                    {
                        continue;
                    }
                    let mut deps = HashSet::new();
                    reads(expr, &mut deps);
                    if deps.iter().any(|name| writes.contains_key(name)) {
                        continue;
                    }
                    serial += 1;
                    let name = format!("__opt_licm_{serial}__");
                    moved.push(json!({"op":"assign","target":name,"expr":expr}));
                    inst["expr"] = json!({"op":"local","name":name});
                }
            }
            blocks[pre].instructions.extend(moved);
        }
    }
}

pub(super) fn run(blocks: &mut Vec<Block>) {
    for block in blocks.iter_mut() {
        simplify(block);
    }
    let graph = Graph::new(blocks);
    let live = graph.region(0, &[]);
    graph.hoist(blocks, &live);
    let mut index = 0;
    blocks.retain(|_| {
        index += 1;
        live.contains(&(index - 1))
    });
    let mut used = HashSet::new();
    for block in blocks.iter() {
        block_reads(block, &mut used);
    }
    for block in blocks {
        block.instructions.retain(|inst| {
            inst["op"] != "assign"
                || used.contains(inst["target"].as_str().unwrap())
                || reads(&inst["expr"], &mut HashSet::new())
        });
    }
}
