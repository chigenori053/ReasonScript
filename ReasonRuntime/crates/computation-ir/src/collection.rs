//! Ordered storage with a private, rebuildable hash index. Never iterate the
//! randomized table for output, comparisons, metering or checkpoint encoding.
use crate::{RuntimeError, Value};
use std::{cell::RefCell, collections::HashMap, rc::Rc};

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
enum Key {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    String(Rc<str>),
    Enum(Rc<str>, Rc<str>),
}

fn invalid() -> RuntimeError {
    RuntimeError::new("RT-COLLECTION-002", "invalid collection key or entry")
}

impl Key {
    fn from_value(v: &Value) -> Result<Self, RuntimeError> {
        Ok(match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Int(i) => Self::Int(*i),
            Value::Float(f) if f.is_finite() => {
                Self::Float(if *f == 0.0 { 0 } else { f.to_bits() })
            }
            Value::String(s) => Self::String(s.clone()),
            Value::Enum {
                enum_name,
                variant_name,
            } => Self::Enum(enum_name.clone(), variant_name.clone()),
            _ => return Err(invalid()),
        })
    }
}

#[derive(Debug)]
pub struct Collection {
    pub(crate) map: bool,
    pub(crate) rows: Vec<Value>,
    index: HashMap<Key, usize>,
}

impl Collection {
    // One logical typed key + position. String/enum payloads share the row's Rc.
    pub(crate) fn index_bytes(n: usize) -> u64 {
        (n as u64).saturating_mul(48)
    }

    fn key(map: bool, row: &Value) -> Result<Key, RuntimeError> {
        if !map {
            return Key::from_value(row);
        }
        match row {
            Value::MapEntry(pair) if pair.borrow().len() == 2 => Key::from_value(&pair.borrow()[0]),
            _ => Err(invalid()),
        }
    }

    pub(crate) fn build(
        map: bool,
        source: &[Value],
        mut step: impl FnMut() -> Result<(), RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        let mut index = HashMap::with_capacity(source.len());
        let mut rows = Vec::with_capacity(source.len());
        for (i, row) in source.iter().enumerate() {
            step()?;
            // Detach mutable input pairs. Only slot 1 of a MapEntry is writable.
            let row = match row {
                Value::Array(pair) if map => {
                    let pair = pair.borrow();
                    if pair.len() != 2 {
                        return Err(invalid());
                    }
                    Value::MapEntry(Rc::new(RefCell::new(pair.clone())))
                }
                _ => row.clone(),
            };
            if index.insert(Self::key(map, &row)?, i).is_some() {
                return Err(RuntimeError::new(
                    "RT-COLLECTION-001",
                    if map {
                        "duplicate map key"
                    } else {
                        "duplicate set element"
                    },
                ));
            }
            rows.push(row);
        }
        Ok(Self { map, rows, index })
    }

    pub(crate) fn position(&self, key: &Value) -> Result<Option<usize>, RuntimeError> {
        Ok(self.index.get(&Key::from_value(key)?).copied())
    }

    pub(crate) fn append(
        &mut self,
        key: &Value,
        value: Option<&Value>,
    ) -> Result<Value, RuntimeError> {
        let row = match value {
            Some(v) => Value::MapEntry(Rc::new(RefCell::new(vec![key.clone(), v.clone()]))),
            None => key.clone(),
        };
        self.index.insert(Key::from_value(key)?, self.rows.len());
        self.rows.push(row.clone());
        Ok(row)
    }

    // Keep iteration order. The caller charges for the shifted suffix before
    // changing either representation so interruption cannot split the edit.
    pub(crate) fn remove(&mut self, position: usize) -> Result<Value, RuntimeError> {
        let row = self.rows.remove(position);
        self.index.remove(&Self::key(self.map, &row)?);
        for (i, item) in self.rows.iter().enumerate().skip(position) {
            self.index.insert(Self::key(self.map, item)?, i);
        }
        Ok(row)
    }

    pub(crate) fn pair(&self, key: &Value) -> Result<Value, RuntimeError> {
        if !self.map {
            return Err(invalid());
        }
        self.index
            .get(&Key::from_value(key)?)
            .map(|&i| self.rows[i].clone())
            .ok_or_else(|| RuntimeError::new("RT-INDEX-002", "map key not found"))
    }

    pub(crate) fn same(
        &self,
        rhs: &Self,
        mut step: impl FnMut() -> Result<(), RuntimeError>,
    ) -> Result<bool, RuntimeError> {
        if self.map != rhs.map || self.rows.len() != rhs.rows.len() {
            return Ok(false);
        }
        for row in &self.rows {
            step()?;
            let Some(&i) = rhs.index.get(&Self::key(self.map, row)?) else {
                return Ok(false);
            };
            if self.map && *row != rhs.rows[i] {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn deep_clone(&self) -> Self {
        Self {
            map: self.map,
            rows: self.rows.iter().map(Value::deep_clone).collect(),
            index: self.index.clone(),
        }
    }
}
