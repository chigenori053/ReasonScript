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
            Value::Array(a) => Some(Rc::as_ptr(a).cast::<()>()),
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

pub(super) fn decode(nodes: Vec<Node>) -> Result<Vec<Value>, RuntimeError> {
    let mut values = Vec::<Value>::with_capacity(nodes.len());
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
