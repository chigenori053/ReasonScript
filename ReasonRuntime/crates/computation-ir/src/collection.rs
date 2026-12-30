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
    // A loop can retain this allocation without copying the index. Vacant
    // slots release payloads immediately and are never recycled out of order.
    pub(crate) rows: Rc<Vec<Option<Value>>>,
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

    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    pub(crate) fn live(&self) -> impl Iterator<Item = &Value> {
        self.rows.iter().flatten()
    }

    pub(crate) fn build(
        map: bool,
        source: &[Value],
        step: impl FnMut() -> Result<(), RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        Self::from_values(map, source.iter().cloned().map(Ok), step)
    }

    pub(crate) fn from_values(
        map: bool,
        source: impl ExactSizeIterator<Item = Result<Value, RuntimeError>>,
        mut step: impl FnMut() -> Result<(), RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        let mut index = HashMap::with_capacity(source.len());
        let mut rows = Vec::with_capacity(source.len());
        for item in source {
            let mut row = item?;
            step()?;
            if map {
                if let Value::Array(pair) = row {
                    // Transfer fresh pairs; detach only externally aliased inputs.
                    if pair.borrow().len() != 2 {
                        return Err(invalid());
                    }
                    row = Value::MapEntry(if Rc::strong_count(&pair) == 1 {
                        pair
                    } else {
                        Rc::new(RefCell::new(pair.borrow().clone()))
                    });
                }
            }
            if index.insert(Self::key(map, &row)?, rows.len()).is_some() {
                return Err(RuntimeError::new(
                    "RT-COLLECTION-001",
                    if map {
                        "duplicate map key"
                    } else {
                        "duplicate set element"
                    },
                ));
            }
            rows.push(Some(row));
        }
        Ok(Self {
            map,
            rows: Rc::new(rows),
            index,
        })
    }

    pub(crate) fn restore(
        map: bool,
        rows: Rc<Vec<Option<Value>>>,
        mut poll: impl FnMut() -> Result<(), RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        let mut index = HashMap::new();
        for (i, row) in rows.iter().enumerate() {
            poll()?;
            if let Some(v) = row {
                if index.insert(Self::key(map, v)?, i).is_some() {
                    return Err(invalid());
                }
            }
        }
        if !rows.is_empty() && index.len() * 2 <= rows.len() {
            return Err(invalid());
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
        Rc::make_mut(&mut self.rows).push(Some(row.clone()));
        Ok(row)
    }

    pub(crate) fn needs_compaction(&self) -> bool {
        self.len().saturating_sub(1) * 2 <= self.rows.len()
    }

    // The VM precharges compaction before committing a structural edit.
    pub(crate) fn remove(&mut self, position: usize) -> Result<Value, RuntimeError> {
        let compact = self.needs_compaction();
        let rows = Rc::make_mut(&mut self.rows);
        let row = rows[position].take().ok_or_else(invalid)?;
        self.index.remove(&Self::key(self.map, &row)?);
        if compact {
            rows.retain(Option::is_some);
            for (i, item) in rows.iter().flatten().enumerate() {
                *self
                    .index
                    .get_mut(&Self::key(self.map, item)?)
                    .ok_or_else(invalid)? = i;
            }
            // Avoid retaining a high-water allocation after bulk deletion.
            if rows.capacity() > 3 * rows.len() {
                rows.shrink_to_fit();
                self.index.shrink_to_fit();
            }
        }
        Ok(row)
    }

    pub(crate) fn pair(&self, key: &Value) -> Result<Value, RuntimeError> {
        if !self.map {
            return Err(invalid());
        }
        self.index
            .get(&Key::from_value(key)?)
            .and_then(|&i| self.rows[i].clone())
            .ok_or_else(|| RuntimeError::new("RT-INDEX-002", "map key not found"))
    }

    pub(crate) fn same(
        &self,
        rhs: &Self,
        mut step: impl FnMut() -> Result<(), RuntimeError>,
    ) -> Result<bool, RuntimeError> {
        if self.map != rhs.map || self.len() != rhs.len() {
            return Ok(false);
        }
        for row in self.live() {
            step()?;
            let Some(&i) = rhs.index.get(&Self::key(self.map, row)?) else {
                return Ok(false);
            };
            if self.map && Some(row) != rhs.rows[i].as_ref() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn deep_clone(&self) -> Self {
        Self {
            map: self.map,
            rows: Rc::new(
                self.rows
                    .iter()
                    .map(|v| v.as_ref().map(Value::deep_clone))
                    .collect(),
            ),
            index: self.index.clone(),
        }
    }
}
