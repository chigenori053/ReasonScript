//! A postorder value table shared by previous results and frame bindings.
//! Never serialize process addresses. Repeated Rc edges reuse the same node.
use super::*;
use crate::value::{ArrayBuilder, StructValue};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize)]
pub(super) enum Node {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    String(String),
    Json(Json),
    Enum(String, String),
    Optional(Option<usize>),
    Array(Vec<usize>),
    Collection(bool, Vec<usize>), // Legacy dense checkpoint.
    Indexed(bool, usize),
    Rows(Vec<Option<usize>>),
    MapEntry(Vec<usize>),
    Builder(Option<Vec<usize>>),
    Struct(String, BTreeMap<String, usize>),
}

#[derive(Default)]
pub(super) struct Encoder {
    pub nodes: Vec<Node>,
    ids: HashMap<*const (), usize>,
}
impl Encoder {
    pub fn add(&mut self, value: &Value) -> Result<usize, RuntimeError> {
        self.visit(value, 0)
    }
    fn visit(&mut self, v: &Value, depth: usize) -> Result<usize, RuntimeError> {
        if depth > 256 {
            return Err(invalid("checkpoint value nesting exceeds 256"));
        }
        let key = match v {
            Value::Rows(rows) => Some(Rc::as_ptr(rows).cast::<()>()),
            Value::Collection(c) => Some(Rc::as_ptr(c).cast::<()>()),
            Value::MapEntry(a) | Value::Array(a) => Some(Rc::as_ptr(a).cast::<()>()),
            Value::ArrayBuilder(a) => Some(Rc::as_ptr(a).cast::<()>()),
            Value::Struct(a) => Some(Rc::as_ptr(a).cast::<()>()),
            Value::String(a) => Some(Rc::as_ptr(a).cast::<()>()),
            Value::Json(a) => Some(Rc::as_ptr(a).cast::<()>()),
            _ => None,
        };
        if let Some(key) = key {
            if let Some(&id) = self.ids.get(&key) {
                return if id == usize::MAX {
                    Err(invalid("cyclic checkpoint value"))
                } else {
                    Ok(id)
                };
            }
            self.ids.insert(key, usize::MAX);
        }
        let mut children = |items: &Vec<Value>| {
            items
                .iter()
                .map(|v| self.visit(v, depth + 1))
                .collect::<Result<Vec<_>, _>>()
        };
        let node = match v {
            Value::Null => Node::Null,
            Value::Bool(b) => Node::Bool(*b),
            Value::Int(n) => Node::Int(*n),
            Value::Float(x) => Node::Float(x.to_bits()),
            Value::String(s) => Node::String(s.to_string()),
            Value::Json(x) => Node::Json((**x).clone()),
            Value::Enum {
                enum_name,
                variant_name,
            } => Node::Enum(enum_name.to_string(), variant_name.to_string()),
            Value::Optional(x) => {
                Node::Optional(x.as_ref().map(|v| self.visit(v, depth + 1)).transpose()?)
            }
            Value::Collection(c) => {
                let c = c.borrow();
                Node::Indexed(c.map, self.visit(&Value::Rows(c.rows.clone()), depth)?)
            }
            Value::Rows(rows) => Node::Rows(
                rows.iter()
                    .map(|row| row.as_ref().map(|v| self.visit(v, depth + 1)).transpose())
                    .collect::<Result<_, _>>()?,
            ),
            Value::MapEntry(a) => Node::MapEntry(children(&a.borrow())?),
            Value::Array(a) => Node::Array(children(&a.borrow())?),
            Value::ArrayBuilder(a) => {
                Node::Builder(a.borrow().items.as_ref().map(children).transpose()?)
            }
            Value::Struct(s) => Node::Struct(
                s.type_name.clone(),
                s.fields
                    .borrow()
                    .iter()
                    .map(|(k, v)| Ok((k.clone(), self.visit(v, depth + 1)?)))
                    .collect::<Result<_, RuntimeError>>()?,
            ),
            _ => return Err(invalid("unsupported checkpoint handle")),
        };
        let id = self.nodes.len();
        self.nodes.push(node);
        if let Some(key) = key {
            self.ids.insert(key, id);
        }
        Ok(id)
    }
}

pub(super) fn decode(
    nodes: Vec<Node>,
    budget: &ExecutionBudget,
) -> Result<Vec<Value>, RuntimeError> {
    let mut values = Vec::<Value>::with_capacity(nodes.len());
    let mut index_bytes = 0_u64;
    for node in nodes {
        let get = |i: usize| {
            values
                .get(i)
                .cloned()
                .ok_or_else(|| invalid("invalid checkpoint edge"))
        };
        let list = |ids: Vec<usize>| ids.into_iter().map(get).collect::<Result<Vec<_>, _>>();
        let v = match node {
            Node::Null => Value::Null,
            Node::Bool(b) => Value::Bool(b),
            Node::Int(n) => Value::Int(n),
            Node::Float(x) => Value::Float(f64::from_bits(x)),
            Node::String(s) => Value::String(s.into()),
            Node::Json(x) => Value::Json(Rc::new(x)),
            Node::Enum(a, b) => Value::Enum {
                enum_name: a.into(),
                variant_name: b.into(),
            },
            Node::Optional(x) => Value::Optional(x.map(get).transpose()?.map(Box::new)),
            Node::Rows(ids) => Value::Rows(Rc::new(
                ids.into_iter()
                    .map(|id| id.map(get).transpose())
                    .collect::<Result<_, _>>()?,
            )),
            Node::Indexed(map, id) => {
                let Value::Rows(rows) = get(id)? else {
                    return Err(invalid("invalid collection rows"));
                };
                restore_collection(map, rows, budget, &mut index_bytes)?
            }
            Node::Collection(map, ids) => {
                let rows = Rc::new(
                    ids.into_iter()
                        .map(|id| get(id).map(Some))
                        .collect::<Result<_, _>>()?,
                );
                restore_collection(map, rows, budget, &mut index_bytes)?
            }
            Node::MapEntry(ids) => {
                if ids.len() != 2 {
                    return Err(invalid("invalid map entry"));
                }
                Value::MapEntry(Rc::new(RefCell::new(list(ids)?)))
            }
            Node::Array(ids) => Value::Array(Rc::new(RefCell::new(list(ids)?))),
            Node::Builder(ids) => Value::ArrayBuilder(Rc::new(RefCell::new(ArrayBuilder {
                items: ids.map(list).transpose()?,
            }))),
            Node::Struct(type_name, fields) => Value::Struct(Rc::new(StructValue {
                type_name,
                fields: RefCell::new(
                    fields
                        .into_iter()
                        .map(|(k, i)| Ok((k, get(i)?)))
                        .collect::<Result<_, RuntimeError>>()?,
                ),
            })),
        };
        values.push(v);
    }
    Ok(values)
}

fn restore_collection(
    map: bool,
    rows: Rc<Vec<Option<Value>>>,
    budget: &ExecutionBudget,
    index_bytes: &mut u64,
) -> Result<Value, RuntimeError> {
    use crate::collection::Collection;
    *index_bytes =
        index_bytes.saturating_add(Collection::index_bytes(rows.iter().flatten().count()));
    if let Some(limit) = budget.memory_limit {
        if *index_bytes > limit {
            return Err(managed_memory::exceeded(limit));
        }
    }
    let c = Collection::restore(map, rows, || budget.control.check()).map_err(|err| {
        if err.code.starts_with("RT-COLLECTION-") {
            invalid("invalid collection index")
        } else {
            err
        }
    })?;
    Ok(Value::Collection(Rc::new(RefCell::new(c))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_dense_rows_and_shared_sparse_storage() {
        let budget = ExecutionBudget::default();
        let legacy = decode(
            vec![Node::Int(7), Node::Collection(false, vec![0])],
            &budget,
        )
        .unwrap();
        assert_eq!(to_json(&legacy[1]), json!([7]));
        let shared = decode(
            vec![
                Node::Int(9),
                Node::Int(8),
                Node::Rows(vec![Some(0), None, Some(1)]),
                Node::Indexed(false, 2),
            ],
            &budget,
        )
        .unwrap();
        let (Value::Rows(rows), Value::Collection(c)) = (&shared[2], &shared[3]) else {
            panic!("missing collection");
        };
        assert!(Rc::ptr_eq(rows, &c.borrow().rows));
        assert_eq!(to_json(&shared[3]), json!([9, 8]));
        assert_eq!(c.borrow().position(&Value::Int(8)).unwrap(), Some(2));
        let bad = decode(
            vec![
                Node::Int(7),
                Node::Rows(vec![Some(0), Some(0)]),
                Node::Indexed(false, 1),
            ],
            &budget,
        )
        .unwrap_err();
        assert_eq!(bad.code, "RT-CHECKPOINT-001");
    }
}
