//! Static Tensor contracts. Dynamic shapes, storage and tape checks belong to the VM.
use super::{Type, Typed};
use crate::{Diagnostic, Token};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy)]
enum Arg {
    Tensor,
    Operand,
    Data,
    Shape,
    Number,
    Dtype,
    Axis,
    IndexAxis,
    Bool,
    Int,
    Text,
    Bias,
    OptionalShape,
    Parameters,
}

impl Arg {
    fn accepts(self, ty: &Type) -> bool {
        use Arg::*;
        match self {
            Tensor => matches!(ty, Type::Tensor),
            Operand => matches!(ty, Type::Tensor | Type::Int | Type::Float | Type::Scalar),
            Data => match ty {
                Type::Array(t) => matches!(t.as_ref(), Type::Unknown) || Data.accepts(t),
                Type::Int | Type::Float | Type::Scalar | Type::Bool => true,
                _ => false,
            },
            Number => matches!(ty, Type::Int | Type::Float | Type::Scalar),
            Shape => matches!(ty, Type::Array(item) if item.accepts(&Type::Int)),
            Dtype => matches!(ty, Type::String | Type::Null),
            IndexAxis => matches!(ty, Type::Int | Type::Null),
            Axis => matches!(ty, Type::Int | Type::Null) || Shape.accepts(ty),
            Int => matches!(ty, Type::Int),
            Text => matches!(ty, Type::String),
            Bool => matches!(ty, Type::Bool),
            Bias => matches!(ty, Type::Tensor | Type::Null),
            OptionalShape => matches!(ty, Type::Null) || Shape.accepts(ty),
            Parameters => matches!(ty, Type::Array(item) if item.accepts(&Type::Tensor)),
        }
    }
}

pub(super) fn call(
    namespace: Token,
    method: Token,
    args: Vec<Typed>,
    span: Option<(usize, usize)>,
) -> Result<Typed, Diagnostic> {
    use Arg::*;
    let id = format!("{}.{}", namespace.value, method.value);
    let (required, signature, ty): (usize, &[Arg], Type) = match id.as_str() {
        "tensor.linear" => (2, &[Tensor, Tensor, Bias], Type::Tensor),
        "tensor.sigmoid" | "tensor.tanh" | "tensor.gelu" | "tensor.log_softmax" => {
            (1, &[Tensor], Type::Tensor)
        }
        "tensor.leaky_relu" => (2, &[Tensor, Number], Type::Tensor),
        "tensor.dropout" => (5, &[Tensor, Number, Bool, Int, Int], Type::Tensor),
        "tensor.cross_entropy" => (2, &[Tensor, Tensor], Type::Tensor),
        "tensor.clip" => (3, &[Tensor, Number, Number], Type::Tensor),
        "tensor.norm" => (1, &[Tensor, Int], Type::Tensor),
        "tensor.create" => (1, &[Data, Dtype, Text], Type::Tensor),
        "tensor.zeros" => (1, &[Shape, Dtype], Type::Tensor),
        "tensor.full" => (2, &[Shape, Number, Dtype], Type::Tensor),
        "tensor.random_uniform" | "tensor.random_normal" => {
            (1, &[Shape, Number, Number, Int, Int, Text], Type::Tensor)
        }
        "tensor.random_permutation" => (1, &[Int, Int, Int], Type::Tensor),
        "tensor.narrow" => (4, &[Tensor, Int, Int, Int], Type::Tensor),
        "tensor.gather" => (2, &[Tensor, Tensor, Int], Type::Tensor),
        "tensor.cast" => (2, &[Tensor, Text], Type::Tensor),
        "tensor.transpose" => (1, &[Tensor, Int, Int], Type::Tensor),
        "tensor.argmax" => (1, &[Tensor, IndexAxis, Bool], Type::Tensor),
        "tensor.exp" | "tensor.sqrt" => (1, &[Tensor], Type::Tensor),
        "tensor.to_array" => (1, &[Tensor], Type::Array(Type::Unknown.into())),
        "tensor.add" | "tensor.multiply" | "tensor.divide" | "tensor.subtract" => {
            (2, &[Operand, Operand], Type::Tensor)
        }
        "tensor.abs" | "tensor.relu" | "tensor.negate" | "tensor.log" | "tensor.parameter"
        | "tensor.detach" => (1, &[Tensor], Type::Tensor),
        "tensor.matmul" => (2, &[Tensor, Tensor], Type::Tensor),
        "tensor.reshape" => (2, &[Tensor, Shape], Type::Tensor),
        "tensor.softmax" => (1, &[Tensor, Int], Type::Tensor),
        "tensor.sum" | "tensor.mean" | "tensor.min" | "tensor.max" => {
            (1, &[Tensor, Axis, Bool], Type::Tensor)
        }
        "tensor.conv2d" => (
            2,
            &[
                Tensor,
                Tensor,
                Bias,
                OptionalShape,
                OptionalShape,
                OptionalShape,
                Int,
            ],
            Type::Tensor,
        ),
        "tensor.max_pool2d" => (
            2,
            &[Tensor, Shape, OptionalShape, OptionalShape],
            Type::Tensor,
        ),
        "tensor.scalar" => (1, &[Tensor], Type::Scalar),
        "tensor.grad" => (2, &[Tensor, Parameters], Type::Array(Type::Tensor.into())),
        "tensor.load" => (1, &[Text], Type::Tensor),
        "tensor.save" => (2, &[Tensor, Text, Bool], Type::TensorReceipt),
        "optimizer.momentum_velocity" | "optimizer.adam_moment1" | "optimizer.adam_moment2" => {
            (3, &[Tensor, Tensor, Number], Type::Tensor)
        }
        "optimizer.momentum" => (5, &[Tensor, Tensor, Tensor, Number, Number], Type::Tensor),
        "optimizer.adam" => (
            9,
            &[
                Tensor, Tensor, Tensor, Tensor, Int, Number, Number, Number, Number,
            ],
            Type::Tensor,
        ),
        "optimizer.adamw" => (
            10,
            &[
                Tensor, Tensor, Tensor, Tensor, Int, Number, Number, Number, Number, Number,
            ],
            Type::Tensor,
        ),
        "optimizer.sgd" => (3, &[Tensor, Tensor, Number], Type::Tensor),
        _ => return Err(method.error("NATIVE-UNSUPPORTED", format!("unsupported function: {id}"))),
    };
    if !(required..=signature.len()).contains(&args.len()) {
        return Err(method.error(
            "TYP-0002",
            format!(
                "{id} expects {required}..={} arguments, got {}",
                signature.len(),
                args.len()
            ),
        ));
    }
    for (i, (spec, arg)) in signature.iter().zip(&args).enumerate() {
        if !spec.accepts(&arg.ty) {
            if matches!(spec, Tensor) {
                return Err(method.error("TYP-0001", "TSF-015 Tensor argument type mismatch"));
            }
            return Err(method.error(
                "TYP-0001",
                format!(
                    "{id} argument {} requires {spec:?}, received {:?}",
                    i + 1,
                    arg.ty
                ),
            ));
        }
    }
    if namespace.value == "tensor" {
        validate_literals(method, &args)?;
    }
    let arguments: Vec<_> = args.into_iter().map(|a| a.ir).collect();
    let mut ir =
        json!({"op":format!("call_{}",namespace.value),"function_id":id,"arguments":arguments});
    if let Some((line, column)) = span {
        ir["source_span"] = json!({"line":line,"column":column});
    }
    Ok(Typed { ty, ir })
}

// None means a dynamic extent. Never evaluate a call to infer a shape.
fn literal_shape(at: Token, expr: &Value) -> Result<Option<Vec<usize>>, Diagnostic> {
    if let Some(items) = expr["elements"].as_array() {
        if items.is_empty() {
            return Err(at.error("TYP-0001", "TSF-009 Empty tensor is not allowed"));
        }
        let mut inner = None;
        for item in items {
            let Some(shape) = literal_shape(at, item)? else {
                return Ok(None);
            };
            if inner.as_ref().is_some_and(|prev| *prev != shape) {
                return Err(at.error("TYP-0001", "TSF-017 Tensor input array must be rectangular"));
            }
            inner = Some(shape);
        }
        let mut shape = vec![items.len()];
        shape.extend(inner.unwrap_or_default());
        return Ok(Some(shape));
    }
    if expr["op"] == "unary" && expr["operator"] == "Negate" {
        return literal_shape(at, &expr["operand"]);
    }
    Ok((expr["op"] == "const").then(Vec::new))
}

fn known_shape(at: Token, expr: &Value) -> Result<Option<Vec<usize>>, Diagnostic> {
    match expr["function_id"].as_str() {
        Some("tensor.create") => literal_shape(at, &expr["arguments"][0]),
        Some("tensor.relu" | "tensor.parameter" | "tensor.detach" | "tensor.softmax") => {
            known_shape(at, &expr["arguments"][0])
        }
        _ => Ok(None),
    }
}

fn integer(v: &Value) -> Option<i64> {
    if v["op"] == "unary" && v["operator"] == "Negate" {
        integer(&v["operand"])?.checked_neg()
    } else {
        v["value"].as_i64()
    }
}

fn validate_literals(at: Token, args: &[Typed]) -> Result<(), Diagnostic> {
    let left = &args[0].ir;
    match at.value {
        "create" | "cast" | "random_uniform" | "random_normal" => {
            if at.value == "create" {
                literal_shape(at, left)?;
            }
            let index = if at.value.starts_with("random_") {
                5
            } else {
                1
            };
            if let Some(dtype) = args.get(index).and_then(|v| v.ir["value"].as_str()) {
                if !matches!(dtype, "bool" | "i32" | "i64" | "f32" | "f64") {
                    return Err(at.error("TYP-0001", format!("TSF-002 unsupported dtype: {dtype}")));
                }
            }
        }
        "matmul" => {
            if let (Some(a), Some(b)) = (known_shape(at, left)?, known_shape(at, &args[1].ir)?) {
                if a.len() != 2 || b.len() != 2 || a[1] != b[0] {
                    return Err(at.error("TYP-0001", "TSF-008 tensor.matmul dimension mismatch"));
                }
            }
        }
        "softmax" if args.len() == 2 => {
            if let (Some(shape), Some(axis)) = (known_shape(at, left)?, integer(&args[1].ir)) {
                let rank = shape.len() as i64;
                if !(-rank..rank).contains(&axis) {
                    return Err(at.error("TYP-0001", "TSF-005 axis is out of range"));
                }
            }
        }
        "reshape" => {
            if let (Some(shape), Some(dims)) =
                (known_shape(at, left)?, args[1].ir["elements"].as_array())
            {
                let Some(target) = dims.iter().map(integer).collect::<Option<Vec<_>>>() else {
                    return Ok(());
                };
                let mut inferred = false;
                let mut size = Some(1i64);
                for d in target {
                    if d == -1 && !inferred {
                        inferred = true;
                    } else if d <= 0 {
                        size = None;
                    } else {
                        size = size.and_then(|n| n.checked_mul(d));
                    }
                }
                let source = shape.iter().product::<usize>() as i64;
                if !size.is_some_and(|n| {
                    if inferred {
                        source % n == 0
                    } else {
                        source == n
                    }
                }) {
                    return Err(at.error("TYP-0001", "TSF-007 reshape element count mismatch"));
                }
            }
        }
        _ => (),
    }
    Ok(())
}
