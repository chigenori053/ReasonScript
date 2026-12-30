//! Ordered keyed arrays. The same fingerprint can be reconstructed from JSON
//! alone. Native collections guarantee distinct keys, so their edits can skip
//! classification and touch only the affected predecessor links.
use super::{hash_leaf, hash_tree, pointer, Json, Path, TraceState};
use serde_json::json;
use std::collections::HashSet;

type Digest = [u8; 32];

// A singleton array distinguishes a pair's key from a set element.
// Enums are serialized as objects. Other objects are handled positionally.
fn token(row: &Json) -> Option<String> {
    let key = match row {
        Json::Array(pair) if pair.len() == 2 => &pair[0],
        other => other,
    };
    if key.is_array()
        || (key.is_object()
            && !(key["enum_name"].is_string()
                && key["variant_name"].is_string()
                && key.as_object()?.len() == 2))
    {
        return None;
    }
    Some(if row.is_array() {
        json!([key]).to_string()
    } else {
        key.to_string()
    })
}

fn link(path: &[String], prev: Option<&str>, key: &str, out: &mut Digest) {
    hash_leaf(path, &json!({"link":[prev,key]}), out);
}

fn payload(path: &[String], key: String, row: &Json, out: &mut Digest) {
    if let Json::Array(pair) = row {
        let mut child = path.to_vec();
        child.push(key);
        tree(&child, &pair[1], out);
    }
}

pub(super) fn tree(path: &[String], value: &Json, out: &mut Digest) {
    match value {
        Json::Array(rows) => {
            let mut seen = HashSet::new();
            if !rows
                .iter()
                .all(|row| token(row).is_some_and(|key| seen.insert(key)))
            {
                hash_tree(path, value, out);
                return;
            }
            hash_leaf(path, &json!({"keyed":rows.len()}), out);
            let mut prev = None;
            for row in rows {
                let key = token(row).unwrap();
                link(path, prev.as_deref(), &key, out);
                payload(path, key.clone(), row, out);
                prev = Some(key);
            }
        }
        Json::Object(fields) => {
            hash_leaf(path, &json!({"object":true}), out);
            for (name, field) in fields {
                let mut child = path.to_vec();
                child.push(name.clone());
                tree(&child, field, out);
            }
        }
        scalar => hash_leaf(path, scalar, out),
    }
}

// XOR is symmetric, so insertion and removal use the same link update.
pub(super) fn edit(path: &[String], rows: &[Json], index: usize, append: Option<&Json>) -> Digest {
    let mut out = [0; 32];
    let longer = rows.len() + usize::from(append.is_some());
    for len in [longer - 1, longer] {
        hash_leaf(path, &json!({"keyed":len}), &mut out);
    }
    let row = append.unwrap_or_else(|| &rows[index]);
    let prev = index.checked_sub(1).and_then(|i| token(&rows[i]));
    let key = token(row).expect("native row key");
    link(path, prev.as_deref(), &key, &mut out);
    if let Some(next) = rows.get(index + 1).and_then(token) {
        link(path, Some(&key), &next, &mut out);
        link(path, prev.as_deref(), &next, &mut out);
    }
    payload(path, key, row, &mut out);
    out
}

pub(super) struct Scope {
    pub path: Path,
    // An ordinary array may change classification on a write. Recompute
    // that subtree only, never its containing map or sibling bindings.
    enclosing: Option<Path>,
}

impl Scope {
    pub fn direct(&self) -> bool {
        self.enclosing.is_none()
    }

    pub fn enclosing_hash(&self, state: &TraceState) -> Digest {
        let mut result = [0; 32];
        if let Some(p) = &self.enclosing {
            tree(
                &self.path,
                state.state[&p[0]].pointer(&pointer(&p[1..])).unwrap(),
                &mut result,
            );
        }
        result
    }
}

impl TraceState {
    pub(super) fn scope(&self, path: &[String]) -> Option<Scope> {
        if !self.keyed {
            return None;
        }
        let mut stable = vec![path[0].clone()];
        let mut i = 1;
        if path.len() > 1 {
            let mut node = &self.state[&path[0]];
            while i < path.len() {
                if let Json::Array(rows) = node {
                    if !self.native.contains(&path[..i]) {
                        return Some(Scope {
                            path: stable,
                            enclosing: Some(path[..i].to_vec()),
                        });
                    }
                    // Only the value of a map entry is mutable.
                    let row = &rows[path[i].parse::<usize>().unwrap()];
                    debug_assert_eq!(path[i + 1], "1");
                    stable.push(token(row).unwrap());
                    node = &row[1];
                    i += 2;
                } else {
                    stable.push(path[i].clone());
                    node = &node[&path[i]];
                    i += 1;
                }
            }
        }
        Some(Scope {
            path: stable,
            enclosing: None,
        })
    }
}
