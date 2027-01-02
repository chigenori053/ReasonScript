//! Composite values use the existing array, struct and index instructions.
//! Tuples keep positional order. Maps carry key/value pairs, never stringified keys.
use super::{helpers::Helper, Context, Typed};
use crate::namespace::Program;
use crate::parser::{Expr, Type};
use crate::{Diagnostic, Token};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

impl Type {
    pub(super) fn accepts(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Scalar, Self::Int | Self::Float | Self::Bool)
            | (Self::Int | Self::Float | Self::Bool, Self::Scalar) => true,
            (_, Self::Unknown) | (Self::Unknown, _) => true,
            (Self::Optional(a), Self::Optional(b))
            | (Self::Array(a), Self::Array(b))
            | (Self::Set(a), Self::Set(b)) => a.accepts(b),
            (Self::Map(k, v), Self::Map(k2, v2)) => k.accepts(k2) && v.accepts(v2),
            (Self::Tuple(a), Self::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.accepts(y))
            }
            _ => self == other,
        }
    }

    pub(super) fn require(
        &self,
        actual: &Type,
        at: Token,
        code: &'static str,
        context: &str,
    ) -> Result<(), Diagnostic> {
        match (self, actual) {
            (Self::Optional(a), Self::Optional(b))
            | (Self::Array(a), Self::Array(b))
            | (Self::Set(a), Self::Set(b)) => a.require(b, at, code, context),
            (Self::Map(k, v), Self::Map(k2, v2)) => {
                k.require(k2, at, code, context)?;
                v.require(v2, at, code, context)
            }
            (Self::Tuple(a), Self::Tuple(b)) => {
                if a.len() != b.len() {
                    return Err(at.error("TYP-0001", "CV5-2 tuple size mismatch"));
                }
                for (x, y) in a.iter().zip(b.iter()) {
                    x.require(y, at, code, context)?;
                }
                Ok(())
            }
            _ if self.accepts(actual) => Ok(()),
            (Self::Optional(_), _) => Err(at.error(
                "TYP-0001",
                format!(
                    "OV-3 OptionalAssignmentTypeMismatch: expected {}, received {}",
                    self.label(),
                    actual.label()
                ),
            )),
            (_, Self::Optional(_)) => Err(at.error("TYP-0001", "OV-4 CannotUseOptionalAsValue")),
            _ => Err(at.error(
                code,
                format!(
                    "{context}: expected {}, received {}",
                    self.label(),
                    actual.label()
                ),
            )),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Optional(t) => format!("optional<{}>", t.label()),
            Self::Array(t) => format!("[{}]", t.label()),
            Self::Set(t) => format!("set<{}>", t.label()),
            Self::Map(k, v) => format!("map<{},{}>", k.label(), v.label()),
            Self::Tuple(items) => format!(
                "({})",
                items.iter().map(Type::label).collect::<Vec<_>>().join(", ")
            ),
            Self::Named(name) => name.to_string(),
            _ => format!("{self:?}"),
        }
    }

    pub(super) fn unique(&self) -> Option<Helper> {
        match self {
            Self::Map(..) => Some(Helper::UniqueKeys),
            Self::Set(_) => Some(Helper::UniqueItems),
            _ => None,
        }
    }
    pub(super) fn layout(&self, ctx: &Context) -> Value {
        match self {
            Self::GraphSummary => json!({"unsupported":"NamedTypeNode(name='GraphSummary')"}),
            Self::Tensor => json!({"unsupported":"NamedTypeNode(name='Tensor')"}),
            Self::Optional(inner) => json!({"optional":inner.layout(ctx)}),
            Self::Named(name) if ctx.enums.contains_key(name.as_ref()) => {
                json!({"unsupported":format!("NamedTypeNode(name='{name}')")})
            }
            Self::Named(name) => json!({"struct":format!("{}.{name}",ctx.owners[name.as_ref()])}),
            Self::Array(item) => json!({"array":item.layout(ctx)}),
            Self::Set(item) => json!({"array":item.layout(ctx),"collection":"set"}),
            Self::Tuple(items) => {
                json!({"tuple":items.iter().map(|t|t.layout(ctx)).collect::<Vec<_>>()})
            }
            Self::Map(k, v) => {
                json!({"array":{"tuple":[k.layout(ctx),v.layout(ctx)]},"collection":"map"})
            }
            _ => json!(format!("{self:?}")),
        }
    }
}

impl Context<'_, '_> {
    fn valid_key(&self, ty: &Type) -> bool {
        matches!(
            ty,
            Type::Int | Type::Bool | Type::String | Type::Float | Type::Null
        ) || matches!(ty, Type::Named(name) if self.enums.contains_key(name.as_ref()))
    }

    pub(super) fn check_type(&self, ty: &Type, at: Token) -> Result<(), Diagnostic> {
        match ty {
            Type::Named(name)
                if !self.enums.contains_key(name.as_ref())
                    && !self.records.contains_key(name.as_ref()) =>
            {
                return Err(at.error(
                    "TYP-0001",
                    format!("TYPE-V001 TV-4 unresolved composite type: {name}"),
                ))
            }
            Type::Set(t) if !self.valid_key(t) => {
                return Err(at.error("TYP-0001", "CV5-3 set elements must be hashable"))
            }
            Type::Map(k, _) if !self.valid_key(k) => {
                return Err(at.error("TYP-0001", "CV5-4 map keys must be valid key types"))
            }
            Type::Optional(t) | Type::Array(t) | Type::Set(t) => self.check_type(t, at)?,
            Type::Map(k, v) => {
                self.check_type(k, at)?;
                self.check_type(v, at)?;
            }
            Type::Tuple(items) => {
                for item in items.iter() {
                    self.check_type(item, at)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    pub(super) fn layouts(&self, module: &Program) -> Result<Value, Diagnostic> {
        // Only direct named fields require a complete, finite inline layout.
        let mut pending = HashMap::new();
        let mut users = HashMap::<&str, Vec<&str>>::new();
        let mut ready = Vec::new();
        for r in &module.records {
            let mut count = 0;
            for (_, ty) in &r.fields {
                if let Type::Named(name) = ty {
                    self.check_type(ty, r.name)?;
                    if self.enums.contains_key(name.as_ref()) {
                        continue;
                    }
                    users.entry(name).or_default().push(r.name.value);
                    count += 1;
                }
            }
            pending.insert(r.name.value, count);
            if count == 0 {
                ready.push(r.name.value);
            }
        }
        while let Some(name) = ready.pop() {
            for user in users.remove(name).unwrap_or_default() {
                let count = pending.get_mut(user).unwrap();
                *count -= 1;
                if *count == 0 {
                    ready.push(user);
                }
            }
        }
        if let Some(r) = module.records.iter().find(|r| pending[r.name.value] > 0) {
            return Err(r.name.error("TYP-0001", "TV-8 RecursiveStructDefinition"));
        }
        let mut layouts = json!({});
        for r in &module.records {
            let mut fields = json!({});
            for (name, ty) in &r.fields {
                if fields.get(name.value).is_some() {
                    return Err(name.error(
                        "TYP-0001",
                        format!("TV-3 duplicate struct field: {}", name.value),
                    ));
                }
                self.check_type(ty, *name)?;
                fields[name.value] = ty.layout(self);
            }
            layouts[format!("{}.{}", module.owners[r.name.value], r.name.value)] =
                json!({"type_name":r.name.value,"fields":fields});
        }
        for f in module.functions.iter().chain(&module.calculations) {
            for (p, ty) in &f.parameters {
                self.check_type(ty, *p)?;
            }
            if let Some(ty) = &f.returns {
                self.check_type(ty, f.name)?;
            }
        }
        Ok(layouts)
    }

    pub(super) fn record(
        &self,
        t: Token,
        fields: &[(Token, Expr)],
        names: &HashMap<&str, Type>,
        scope: &super::control::Scope,
    ) -> Result<Typed, Diagnostic> {
        let def = self
            .records
            .get(t.value)
            .ok_or_else(|| t.error("TYP-0001", format!("TV-4 unknown struct type: {}", t.value)))?;
        let mut values = HashMap::new();
        for (name, value) in fields {
            if values.insert(name.value, value).is_some() {
                return Err(name.error("PAR-0001", "EX-201A-001 duplicate struct literal field"));
            }
        }
        if let Some(name) = def
            .fields
            .iter()
            .map(|(name, _)| name.value)
            .filter(|name| !values.contains_key(name))
            .min()
        {
            return Err(t.error(
                "TYP-0001",
                format!("TV-5 MissingFieldInitialization: {name}"),
            ));
        }
        let mut ir = json!({});
        for (name, expected) in &def.fields {
            let item = self.expression(values.remove(name.value).unwrap(), names, scope)?;
            expected.require(&item.ty, t, "TYP-0001", "TYPE-V003 struct field mismatch")?;
            ir[name.value] = item.ir;
        }
        if let Some(name) = values.keys().min() {
            return Err(t.error("TYP-0001", format!("TV-6 unknown field: {name}")));
        }
        Ok(Typed {
            ty: Type::Named(t.value.into()),
            ir: json!({"op":"struct","type_name":t.value,"fields":ir}),
        })
    }

    pub(super) fn member(&self, base: Typed, field: Token) -> Result<Typed, Diagnostic> {
        let member = field.value;
        let ty = match base.ty {
            Type::GraphSummary => match member {
                "status" => Type::String,
                "proof_path" | "dependencies" => Type::Array(Type::String.into()),
                "admitted" | "resource_limit" => Type::Bool,
                "work" => Type::Int,
                _ => {
                    return Err(field.error(
                        "TYP-0001",
                        format!("TV-9 unknown field {member} on GraphSummary"),
                    ))
                }
            },
            Type::Named(name) => self
                .records
                .get(name.as_ref())
                .and_then(|r| r.fields.iter().find(|(t, _)| t.value == member))
                .map(|(_, ty)| ty.clone())
                .ok_or_else(|| {
                    field.error("TYP-0001", format!("TV-9 unknown field {member} on {name}"))
                })?,
            Type::Array(_) | Type::Tuple(_) | Type::Map(..) | Type::Set(_)
                if member == "length" =>
            {
                Type::Int
            }
            Type::Tuple(items) if member.bytes().all(|c| c.is_ascii_digit()) => {
                let i = member.parse::<usize>().unwrap_or(usize::MAX);
                let ty = items
                    .get(i)
                    .ok_or_else(|| field.error("TYP-0001", "CV5-2 tuple index out of range"))?;
                return Ok(Typed {
                    ty: ty.clone(),
                    ir: index(base.ir, Typed::int(i as i64).ir),
                });
            }
            _ => return Err(field.error("TYP-0001", "TV-9 field access requires valid field")),
        };
        Ok(Typed {
            ty,
            ir: json!({"op":"member","object":base.ir,"member":member}),
        })
    }

    pub(super) fn index(&self, t: Token, base: Typed, key: Typed) -> Result<Typed, Diagnostic> {
        match base.ty {
            Type::Array(item) => {
                if key.ty != Type::Int {
                    return Err(t.error("TYP-0001", "CV5-6 index expression must be int"));
                }
                Ok(Typed {
                    ty: (*item).clone(),
                    ir: index(base.ir, key.ir),
                })
            }
            Type::Map(k, v) => {
                if !k.accepts(&key.ty) {
                    return Err(t.error(
                        "TYP-0001",
                        format!(
                            "CV5-8 map key mismatch: expected {k:?}, received {:?}",
                            key.ty
                        ),
                    ));
                }
                let pair = self.helpers.call(Helper::Pair, vec![base.ir, key.ir]);
                Ok(Typed {
                    ty: (*v).clone(),
                    ir: index(pair, Typed::int(1).ir),
                })
            }
            _ => Err(t.error("TYP-0001", "CV5-7 index access requires collection type")),
        }
    }
}

pub(super) fn index(collection: Value, index: Value) -> Value {
    json!({"op":"index","collection":collection,"index":index})
}

fn common<'a>(
    t: Token,
    mut items: impl Iterator<Item = &'a Typed>,
    code: &str,
) -> Result<Type, Diagnostic> {
    let Some(first) = items.next() else {
        return Ok(Type::Unknown);
    };
    if items.any(|item| !first.ty.accepts(&item.ty)) {
        return Err(t.error(
            "TYP-0001",
            format!("{code} collection element type mismatch"),
        ));
    }
    Ok(first.ty.clone())
}

pub(super) fn literal(
    t: Token,
    items: Vec<Typed>,
    optimized: bool,
    ctx: &Context<'_, '_>,
) -> Result<Typed, Diagnostic> {
    let map = t.value == "map";
    if map || t.value == "set" {
        let mut keys = HashSet::new();
        for item in items.iter().step_by(if map { 2 } else { 1 }) {
            if !ctx.valid_key(&item.ty) {
                return Err(t.error(
                    "TYP-0001",
                    if map {
                        "CV5-4 map keys must be valid key types"
                    } else {
                        "CV5-3 set elements must be hashable"
                    },
                ));
            }
            if item.ir["op"] != "const" && item.ir["op"] != "enum_value" {
                continue;
            }
            if !keys.insert(&item.ir) {
                // A collision discovered only after folding must fail at runtime
                // just as the original dynamic expression would.
                if optimized {
                    continue;
                }
                return Err(t.error(
                    "TYP-0001",
                    if map {
                        "CV5-5 duplicate map key"
                    } else {
                        "CV5-3 DuplicateSetElement"
                    },
                ));
            }
        }
    }
    let ty = match t.value {
        "(" => Type::Tuple(items.iter().map(|e| e.ty.clone()).collect()),
        "map" => Type::Map(
            common(t, items.iter().step_by(2), "CV5-4")?.into(),
            common(t, items.iter().skip(1).step_by(2), "CV5-10")?.into(),
        ),
        "set" => Type::Set(common(t, items.iter(), "CV5-3")?.into()),
        _ => Type::Array(common(t, items.iter(), "CV5-1")?.into()),
    };
    let elements: Vec<_> = if map {
        items
            .chunks_exact(2)
            .map(|pair| json!({"op":"array","elements":[pair[0].ir,pair[1].ir]}))
            .collect()
    } else {
        items.into_iter().map(|x| x.ir).collect()
    };
    let mut ir = json!({"op":"array","elements":elements});
    if let Some(check) = ty.unique() {
        ir = ctx.helpers.call(check, vec![ir]);
    }
    Ok(Typed { ty, ir })
}

pub(super) fn array_call(
    t: Token,
    args: Vec<Typed>,
    (line, column): (usize, usize),
    emit_span: bool,
) -> Result<Typed, Diagnostic> {
    let name = t.value;
    if !matches!(name, "append" | "prepend" | "concat") {
        return Err(t.error("NATIVE-UNSUPPORTED", "unsupported array operation"));
    }
    let [a, b] = args.as_slice() else {
        return Err(t.error(
            "TYP-0001",
            format!("COLL-001 array.{name} argument count mismatch"),
        ));
    };
    let Type::Array(element) = &a.ty else {
        return Err(t.error(
            "TYP-0001",
            format!("COLL-002 array.{name} first argument must be an array"),
        ));
    };
    let (actual, what, mut ir) = if name == "concat" {
        let Type::Array(other) = &b.ty else {
            return Err(t.error("TYP-0001", format!("COLL-003 array.concat argument type mismatch: expected [{element:?}], received {:?}",b.ty)));
        };
        (
            other.as_ref(),
            "argument",
            json!({"op":"call_array_concat","left":a.ir,"right":b.ir}),
        )
    } else {
        (
            &b.ty,
            "element",
            json!({"op":format!("call_array_{name}"),"collection":a.ir,"item":b.ir}),
        )
    };
    if !element.accepts(actual) {
        return Err(t.error("TYP-0001",format!("COLL-003 array.{name} {what} type mismatch: expected {element:?}, received {actual:?}")));
    }
    if emit_span {
        ir["source_span"] = json!({"line":line,"column":column});
    }
    let ty = if **element == Type::Unknown {
        Type::Array(actual.clone().into())
    } else {
        a.ty.clone()
    };
    Ok(Typed { ty, ir })
}

pub(super) fn operation(
    ns: Token,
    t: Token,
    args: Vec<Typed>,
    mutable: bool,
    span: Option<(usize, usize)>,
) -> Result<Typed, Diagnostic> {
    let name = format!("{}.{}", ns.value, t.value);
    let error = |msg: String| t.error("TYP-0001", msg);
    let arity = match name.as_str() {
        "map.insert" => 3,
        "map.remove" | "map.contains" | "set.add" | "set.remove" | "set.contains" => 2,
        _ => {
            return Err(error(format!(
                "COLL-001 unknown collection operation: {name}"
            )))
        }
    };
    if args.len() != arity {
        return Err(error(format!("COLL-001 {name} argument count mismatch")));
    }
    let (key, value) = match (ns.value, &args[0].ty) {
        ("map", Type::Map(k, v)) => (k.as_ref(), Some(v.as_ref())),
        ("set", Type::Set(k)) => (k.as_ref(), None),
        _ => {
            return Err(error(format!(
                "COLL-002 {name} requires a matching collection"
            )))
        }
    };
    if t.value != "contains" && !mutable {
        return Err(error(format!("CV5-9 {name} requires a mutable binding")));
    }
    if matches!(key, Type::Unknown) || matches!(value, Some(Type::Unknown)) {
        return Err(error(
            "COLL-003 empty collection requires a type annotation".into(),
        ));
    }
    key.require(
        &args[1].ty,
        t,
        "TYP-0001",
        &format!("COLL-003 {name} key or element mismatch"),
    )?;
    if let (Some(v), Some(arg)) = (value, args.get(2)) {
        v.require(&arg.ty, t, "TYP-0001", "COLL-003 map.insert value mismatch")?;
    }
    let mut ir = json!({"op":"call_function","native_collection":true,"name":format!("__native.collections::{name}"),"arguments":args.into_iter().map(|a| a.ir).collect::<Vec<_>>()});
    if let Some((line, column)) = span {
        ir["source_span"] = json!({"line":line,"column":column});
    }
    Ok(Typed { ty: Type::Bool, ir })
}

pub(super) fn builder_call(
    receiver: Token,
    method: Token,
    binding: Option<&Type>,
    args: Vec<Typed>,
    span: Option<(usize, usize)>,
) -> Result<Typed, Diagnostic> {
    let arity = usize::from(method.value == "append");
    if args.len() != arity {
        return Err(method.error("TYP-0001", "COLL-001 builder argument count mismatch"));
    }
    let (ty, mut ir) = if method.value == "builder" {
        (
            Type::Builder(Default::default()),
            json!({"op":"array_builder"}),
        )
    } else {
        let Some(Type::Builder(element)) = binding else {
            return Err(receiver.error(
                "TYP-0001",
                "COLL-004 builder method requires an ArrayBuilder",
            ));
        };
        let ty = if let Some(item) = args.first() {
            // Do not capture a builder in its own inferred element type.
            if item.ty.contains_builder() {
                return Err(method.error("TYP-0001", "COLL-003 nested builder"));
            }
            element.get_or_init(|| item.ty.clone()).require(
                &item.ty,
                method,
                "TYP-0001",
                "COLL-003 builder element type mismatch",
            )?;
            Type::Null
        } else {
            Type::Array(element.get().cloned().unwrap_or(Type::Unknown).into())
        };
        let arguments: Vec<_> = args.into_iter().map(|arg| arg.ir).collect();
        (
            ty,
            json!({"op":"call_array_builder","builder":{"op":"local","name":receiver.value},"method":method.value,"arguments":arguments}),
        )
    };
    if let Some((line, column)) = span {
        ir["source_span"] = json!({"line":line,"column":column});
    }
    Ok(Typed { ty, ir })
}

impl Type {
    fn contains_builder(&self) -> bool {
        match self {
            Type::Builder(_) => true,
            Type::Optional(t) | Type::Array(t) | Type::Set(t) => t.contains_builder(),
            Type::Tuple(items) => items.iter().any(Type::contains_builder),
            Type::Map(k, v) => k.contains_builder() || v.contains_builder(),
            _ => false,
        }
    }
}
