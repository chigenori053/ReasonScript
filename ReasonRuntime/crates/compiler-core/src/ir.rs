//! Scalar subset of the existing computation IR. The frontend never links the VM.
use crate::namespace::Program;
mod collections;
mod control;
mod graph;
mod helpers;
mod tensor;
use crate::{
    inline::Templates,
    parser::{Declaration, Expr, Type},
    Diagnostic, Kind, Token,
};
use serde_json::{json, Value};
use std::collections::HashMap;

struct Typed {
    ty: Type,
    ir: Value,
}

impl Typed {
    fn int(value: i64) -> Self {
        Self {
            ty: Type::Int,
            ir: json!({"op":"const","kind":"int","value":value}),
        }
    }
    fn float(value: f64) -> Self {
        Self {
            ty: Type::Float,
            ir: json!({"op":"const","kind":"float","value":value}),
        }
    }
    fn boolean(value: bool) -> Self {
        Self {
            ty: Type::Bool,
            ir: json!({"op":"const","kind":"bool","value":value}),
        }
    }

    fn unary(self, op: Token, optimize: bool) -> Result<Self, Diagnostic> {
        if matches!(self.ty, Type::Optional(_)) {
            return Err(op.error("TYP-0001", "OV-4 CannotUseOptionalAsValue"));
        }
        let operator = match (op.value, &self.ty) {
            ("!", Type::Bool | Type::Scalar) => "Not",
            ("-", Type::Int | Type::Float | Type::Scalar) => "Negate",
            ("!", _) => return Err(op.error("TYP-0001", "TYPE-V006 logical operand must be Bool")),
            _ => {
                return Err(op.error(
                    "TYP-0001",
                    "TYPE-V004 arithmetic operand must be Int or Float",
                ))
            }
        };
        if optimize {
            let value = &self.ir["value"];
            if let Some(v) = value.as_bool() {
                return Ok(Self::boolean(!v));
            }
            if value.is_f64() {
                return Ok(Self::float(-value.as_f64().unwrap()));
            }
            if let Some(v) = value.as_i64().and_then(i64::checked_neg) {
                return Ok(Self::int(v));
            }
        }
        Ok(Self {
            ty: self.ty,
            ir: json!({"op":"unary","operator":operator,"operand":self.ir}),
        })
    }

    fn binary(self, op: Token, rhs: Self, optimize: bool) -> Result<Self, Diagnostic> {
        if (matches!(self.ty, Type::Optional(_)) || matches!(rhs.ty, Type::Optional(_)))
            && (!matches!(op.value, "==" | "!=") || !self.ty.accepts(&rhs.ty))
        {
            return Err(op.error("TYP-0001", "OV-4 CannotUseOptionalAsValue"));
        }
        let (family, operator) = match op.value {
            "+" => ("binary", "Add"),
            "-" => ("binary", "Subtract"),
            "*" => ("binary", "Multiply"),
            "/" => ("binary", "Divide"),
            "%" => ("binary", "Modulo"),
            "==" => ("comparison", "Equal"),
            "!=" => ("comparison", "NotEqual"),
            ">" => ("comparison", "GreaterThan"),
            ">=" => ("comparison", "GreaterThanOrEqual"),
            "<" => ("comparison", "LessThan"),
            "<=" => ("comparison", "LessThanOrEqual"),
            "&&" => ("logical", "And"),
            "||" => ("logical", "Or"),
            _ => return Err(op.error("NATIVE-UNSUPPORTED", "unsupported operator")),
        };
        let numeric = matches!(self.ty, Type::Int | Type::Float | Type::Scalar)
            && matches!(rhs.ty, Type::Int | Type::Float | Type::Scalar);
        let invalid = match family {
            "binary" if !numeric => Some("TYPE-V004 arithmetic operands must be Int or Float"),
            "logical" if !self.ty.accepts(&Type::Bool) || !rhs.ty.accepts(&Type::Bool) => {
                Some("TYPE-V006 logical operands must be Bool")
            }
            "comparison" if !numeric && !self.ty.accepts(&rhs.ty) => {
                Some("TYPE-V005 comparison operands must have the same type")
            }
            "comparison"
                if !matches!(
                    self.ty,
                    Type::Int | Type::Float | Type::Scalar | Type::String
                ) && !matches!(op.value, "==" | "!=") =>
            {
                Some("CV-2 comparison operands must be comparable")
            }
            _ => None,
        };
        if let Some(msg) = invalid {
            return Err(op.error("TYP-0001", msg));
        }
        if optimize {
            if let Some(folded) = fold(op.value, &self.ir["value"], &rhs.ir["value"]) {
                return Ok(folded);
            }
        }
        Ok(Self {
            ty: if family == "binary" {
                if self.ty == Type::Scalar || rhs.ty == Type::Scalar {
                    Type::Scalar
                } else if op.value == "/" || self.ty == Type::Float || rhs.ty == Type::Float {
                    Type::Float
                } else {
                    Type::Int
                }
            } else {
                Type::Bool
            },
            ir: json!({"op":family,"operator":operator,"left":self.ir,"right":rhs.ir}),
        })
    }
}

// Preserve numeric failures as runtime operations, including overflow and modulo by zero.
fn fold(op: &str, left: &Value, right: &Value) -> Option<Typed> {
    if let Some(a) = left.as_bool() {
        return Some(Typed::boolean(match op {
            "&&" => a && right.as_bool()?,
            "||" => a || right.as_bool()?,
            "==" => a == right.as_bool()?,
            "!=" => a != right.as_bool()?,
            _ => return None,
        }));
    }
    if let Some(a) = left.as_str() {
        let b = right.as_str()?;
        return Some(Typed::boolean(match op {
            "==" => a == b,
            "!=" => a != b,
            ">" => a > b,
            "<" => a < b,
            ">=" => a >= b,
            "<=" => a <= b,
            _ => return None,
        }));
    }
    if op == "/" || left.is_f64() || right.is_f64() {
        let (a, b) = (left.as_f64()?, right.as_f64()?);
        let n = match op {
            "+" => a + b,
            "-" => a - b,
            "*" => a * b,
            "/" => a / b,
            "%" => {
                let r = a % b;
                if r != 0.0 && r.is_sign_negative() != b.is_sign_negative() {
                    r + b
                } else {
                    r
                }
            }
            "==" => return Some(Typed::boolean(a == b)),
            "!=" => return Some(Typed::boolean(a != b)),
            ">" => return Some(Typed::boolean(a > b)),
            "<" => return Some(Typed::boolean(a < b)),
            ">=" => return Some(Typed::boolean(a >= b)),
            "<=" => return Some(Typed::boolean(a <= b)),
            _ => return None,
        };
        return n.is_finite().then(|| Typed::float(n));
    }
    let (a, b) = (left.as_i64()?, right.as_i64()?);
    Some(match op {
        "+" => Typed::int(a.checked_add(b)?),
        "-" => Typed::int(a.checked_sub(b)?),
        "*" => Typed::int(a.checked_mul(b)?),
        "%" => {
            // The reference optimizer uses the divisor's sign.
            let r = if b == -1 { 0 } else { a.checked_rem(b)? };
            Typed::int(if r != 0 && (r < 0) != (b < 0) {
                r + b
            } else {
                r
            })
        }
        "==" => Typed::boolean(a == b),
        "!=" => Typed::boolean(a != b),
        ">" => Typed::boolean(a > b),
        ">=" => Typed::boolean(a >= b),
        "<" => Typed::boolean(a < b),
        "<=" => Typed::boolean(a <= b),
        _ => return None,
    })
}

struct Context<'m, 'a> {
    owners: &'m HashMap<&'a str, &'a str>,
    file_mode: bool,
    visible: Option<&'m HashMap<String, &'a str>>,
    enums: &'m HashMap<&'a str, Vec<&'a str>>,
    records: HashMap<&'a str, &'m crate::parser::Record<'a>>,
    helpers: helpers::Helpers,
    signatures: HashMap<&'a str, &'m Declaration<'a>>,
    templates: Option<Templates<'a>>,
}

impl<'a> Context<'_, 'a> {
    fn expression(
        &self,
        expr: &Expr,
        names: &HashMap<&str, Type>,
        scope: &control::Scope,
    ) -> Result<Typed, Diagnostic> {
        let optimize = self.templates.is_some();
        let bindings = &scope.bindings;
        let child = |e| self.expression(e, names, scope);
        match expr {
            Expr::Collection(t, items) => {
                let values = items.iter().map(child).collect::<Result<Vec<_>, _>>()?;
                collections::literal(*t, values, optimize, self)
            }
            Expr::Struct(t, fields) => self.record(*t, fields, names, scope),
            Expr::Member(base, field) => {
                if let Expr::Atom(name) = base.as_ref() {
                    if let Some(variants) = self.enums.get(name.value) {
                        if !variants.contains(&field.value) {
                            return Err(
                                field.error("TYP-0001", "ESR-001 ESR-004 unknown enum variant")
                            );
                        }
                        return Ok(Typed {
                            ty: Type::Named(name.value.into()),
                            ir: json!({"op":"enum_value","enum_name":name.value,"variant_name":field.value}),
                        });
                    }
                }
                self.member(child(base)?, *field)
            }
            Expr::Binary(op, base, index) if op.value == "[" => {
                let collection = child(base)?;
                let key = child(index)?;
                if let Type::Tuple(items) = &collection.ty {
                    let slot = match index.as_ref() {
                        Expr::Atom(token) => token.value.parse::<usize>().ok(),
                        _ => None,
                    }
                    .ok_or_else(|| {
                        op.error("TYP-0001", "CV5-2 tuple index must be an integer literal")
                    })?;
                    let ty = items
                        .get(slot)
                        .ok_or_else(|| op.error("TYP-0001", "CV5-2 tuple index out of range"))?;
                    return Ok(Typed {
                        ty: ty.clone(),
                        ir: collections::index(collection.ir, key.ir),
                    });
                }
                self.index(*op, collection, key)
            }
            Expr::BuiltinCall(ns, t, args, span) if ns.value == "int" && t.value == "int" => {
                let [arg] = args.as_slice() else {
                    return Err(t.error("TYP-0002", "int expects one argument"));
                };
                let value = child(arg)?;
                if !matches!(value.ty, Type::Int | Type::Float) {
                    return Err(t.error("TYP-0001", "expected numeric value"));
                }
                if optimize && value.ir["op"] == "const" {
                    let n = &value.ir["value"];
                    if let Some(i) = n.as_i64() {
                        return Ok(Typed::int(i));
                    }
                    if let Some(f) = n
                        .as_f64()
                        .filter(|&f| f >= i64::MIN as f64 && f < -(i64::MIN as f64))
                    {
                        return Ok(Typed::int(f as i64));
                    }
                }
                let mut ir = json!({"op":"call_cast","name":"int","argument":value.ir});
                if !self.file_mode {
                    ir["source_span"] = json!({"line":span.0,"column":span.1});
                }
                Ok(Typed { ty: Type::Int, ir })
            }
            Expr::BuiltinCall(ns, t, args, span) if matches!(ns.value, "graph" | "relation") => {
                self.graph_call(
                    *ns,
                    *t,
                    args.iter().map(child).collect::<Result<_, _>>()?,
                    (!self.file_mode).then_some(*span),
                )
            }
            Expr::BuiltinCall(ns, t, args, span) if matches!(ns.value, "tensor" | "optimizer") => {
                tensor::call(
                    *ns,
                    *t,
                    args.iter().map(child).collect::<Result<_, _>>()?,
                    (!self.file_mode).then_some(*span),
                )
            }
            Expr::BuiltinCall(ns, t, args, span)
                if ns.value == "array" && t.value == "builder"
                    || !matches!(ns.value, "map" | "set" | "array") =>
            {
                collections::builder_call(
                    *ns,
                    *t,
                    bindings.get(ns.value),
                    args.iter().map(child).collect::<Result<_, _>>()?,
                    (!self.file_mode).then_some(*span),
                )
            }
            Expr::BuiltinCall(ns, t, args, span) if ns.value != "array" => {
                let mutable = matches!(args.first(), Some(Expr::Atom(id)) if bindings.contains_key(id.value) && !scope.immutable.contains(id.value));
                collections::operation(
                    *ns,
                    *t,
                    args.iter().map(child).collect::<Result<_, _>>()?,
                    mutable,
                    (!self.file_mode).then_some(*span),
                )
            }
            Expr::BuiltinCall(_, t, args, span) => collections::array_call(
                *t,
                args.iter().map(child).collect::<Result<_, _>>()?,
                *span,
                !self.file_mode,
            ),
            Expr::String(s) => Ok(Typed {
                ty: Type::String,
                ir: json!({"op":"const","kind":"string","value":s}),
            }),
            Expr::Float(v) => Ok(Typed::float(*v)),
            Expr::Qualified(_, t) => {
                if bindings.contains_key(t.value) {
                    return Err(t.error(
                        "NATIVE-UNSUPPORTED",
                        "qualified calculation is shadowed by a local",
                    ));
                }
                let ty = names.get(t.value).ok_or_else(|| {
                    t.error(
                        "TYP-0001",
                        format!("CAL-020 undefined variable: {}", t.value),
                    )
                })?;
                Ok(Typed {
                    ty: ty.clone(),
                    ir: json!({"op":"local","name":t.value}),
                })
            }
            Expr::Call(prefix, token, args, (line, column)) => {
                let name = token.value;
                let f = self.signatures.get(name).ok_or_else(|| {
                    token.error("NATIVE-UNSUPPORTED", format!("unresolved function: {name}"))
                })?;
                if args.len() != f.parameters.len() {
                    return Err(token.error(
                        "TYP-0002",
                        format!(
                            "FN-005 function argument count mismatch: {}",
                            name.rsplit("::").next().unwrap()
                        ),
                    ));
                }
                let mut arguments = Vec::new();
                for (arg, (_, expected)) in args.iter().zip(&f.parameters) {
                    let actual = child(arg)?;
                    expected.require(
                        &actual.ty,
                        *token,
                        "TYP-0002",
                        "FN-005 function argument mismatch",
                    )?;
                    arguments.push(actual.ir);
                }
                let mut ir = json!({"op":"call_function","name":name,"arguments":arguments});
                if prefix.is_empty() && !self.file_mode {
                    ir["source_span"] = json!({"line":line,"column":column});
                }
                Ok(Typed {
                    ty: f.returns.clone().expect("typed signature"),
                    ir,
                })
            }
            Expr::Atom(t) => {
                match t.value {
                    "none" => Ok(Typed {
                        ty: Type::Optional(Type::Unknown.into()),
                        ir: json!({"op":"optional_none"}),
                    }),
                    "null" => Ok(Typed {
                        ty: Type::Null,
                        ir: json!({"op":"const","kind":"null","value":null}),
                    }),
                    "true" | "false" => Ok(Typed::boolean(t.value == "true")),
                    n if t.token_type == Kind::Number => n.parse().map(Typed::int).map_err(|_| {
                        t.error(
                            "TYP-0001",
                            "EX-V001 IntegerLiteralNode.value must fit int64",
                        )
                    }),
                    name => {
                        let (name, ty) = if let Some(ty) = bindings.get(name) {
                            (name, ty.clone())
                        } else {
                            let actual = self.visible.and_then(|v| v.get(name)).copied();
                            let Some((actual, ty)) =
                                actual.and_then(|key| names.get(key).map(|ty| (key, ty)))
                            else {
                                if self.enums.values().any(|vs| vs.contains(&name)) {
                                    return Err(t.error("TYP-0001","NonExhaustiveMatch ESR-003 enum variants must be qualified"));
                                }
                                return Err(t.error(
                                    "TYP-0001",
                                    format!("CAL-020 undefined variable: {name}"),
                                ));
                            };
                            if bindings.contains_key(actual) {
                                return Err(t.error(
                                    "NATIVE-UNSUPPORTED",
                                    "imported calculation is shadowed by a local",
                                ));
                            }
                            (actual, ty.clone())
                        };
                        Ok(Typed {
                            ty,
                            ir: json!({"op":"local","name":name}),
                        })
                    }
                }
            }
            Expr::Unary(op, inner) if op.value == "some" => {
                let v = child(inner)?;
                Ok(Typed {
                    ty: Type::Optional(v.ty.into()),
                    ir: json!({"op":"optional_some","value":v.ir}),
                })
            }
            Expr::Unary(op, inner) => child(inner)?.unary(*op, optimize),
            Expr::Binary(op, left, right) => {
                let (a, b) = (child(left)?, child(right)?);
                if a.ty.unique().is_some() && a.ty.accepts(&b.ty) && matches!(op.value, "==" | "!=")
                {
                    let same = self
                        .helpers
                        .call(helpers::Helper::SameItems, vec![a.ir, b.ir]);
                    let ir = if op.value == "==" {
                        same
                    } else {
                        json!({"op":"unary","operator":"Not","operand":same})
                    };
                    return Ok(Typed { ty: Type::Bool, ir });
                }
                a.binary(*op, b, optimize)
            }
        }
    }
}

pub(crate) fn lower(module: Program, optimize: bool) -> Result<Value, Diagnostic> {
    let mut ctx = Context {
        owners: &module.owners,
        file_mode: module.file_mode,
        visible: None,
        helpers: Default::default(),
        enums: &module.enums,
        records: module.records.iter().map(|r| (r.name.value, r)).collect(),
        signatures: module.functions.iter().map(|f| (f.name.value, f)).collect(),
        templates: None,
    };
    let mut layouts = ctx.layouts(&module)?;
    let mut entries = json!({});
    let mut functions = Vec::new();
    let mut names = HashMap::new();
    let calculations = &module.calculations;
    let dependencies = crate::resolve::dependency_order(&module)?;
    let indices = dependencies.indices;
    // The VM evaluates calculations sequentially. Preserve source order unless
    // a cross-module read requires a later producer to run first.
    let order: Vec<_> = if dependencies.forward_import {
        indices
            .iter()
            .map(|&i| calculations[i].name.value)
            .collect()
    } else {
        calculations.iter().map(|c| c.name.value).collect()
    };
    // Check all declarations before substitution, even arguments unused by a callee.
    let passes: &[bool] = if optimize { &[false, true] } else { &[false] };
    for &optimized in passes {
        if optimized {
            ctx.templates = Some(Templates::build(&module.functions)?);
            functions.clear();
            names.clear();
        }
        for f in &module.functions {
            let (body, _) = ctx.body(f, true, &names)?;
            if f.public && !optimized {
                let parameters: HashMap<_, _> = f
                    .parameters
                    .iter()
                    .map(|(p, t)| (p.value, t.layout(&ctx)))
                    .collect();
                entries[body["id"].as_str().unwrap()] = json!({"parameters":parameters});
            }
            functions.push(body);
        }
        let offset = functions.len();
        functions.resize(offset + calculations.len(), Value::Null);
        for &i in &indices {
            let calc = &calculations[i];
            ctx.visible = Some(&module.visible[module.calculation_groups[i]]);
            let (body, ty) = ctx.body(calc, false, &names)?;
            functions[offset + i] = body;
            names.insert(calc.name.value, ty);
        }
    }
    let mut calcs = functions.split_off(module.functions.len()).into_iter();
    let mut funcs = functions.into_iter();
    let mut functions = Vec::with_capacity(funcs.len() + calcs.len());
    for (nf, nc) in module.groups {
        functions.extend(funcs.by_ref().take(nf));
        functions.extend(calcs.by_ref().take(nc));
    }
    ctx.helpers.emit(&mut functions);
    layouts["complex.Complex"] =
        json!({"type_name":"Complex","fields":{"re":"Float","im":"Float"}});
    layouts["complex.ComplexState"] = json!({"type_name":"ComplexState","fields":{"amplitudes":{"array":{"struct":"complex.Complex"}},"revision":"Int"}});
    Ok(json!({
        "schema":"reason-computation-ir/0.2","runtime_abi":"reasonscript-runtime/1.0",
        "input_abi":{"version":"reasonscript-input/1.0","entries":entries,"structs":layouts},
        "package":module.package,"calculations":order,"functions":functions,
        "reason_object_bindings":[],"reasoning_bindings":{},"tensor_contract_version":"0.2"
    }))
}
