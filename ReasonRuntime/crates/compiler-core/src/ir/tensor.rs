//! Static operand contracts. Shapes, storage, dtype and tape checks belong to the VM.
use super::{Type, Typed};
use crate::{Diagnostic, Token};
use serde_json::json;

#[derive(Debug, Clone, Copy)]
enum Arg {
    Tensor,
    Operand,
    Data,
    Shape,
    Number,
    Dtype,
    Axis,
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
        "tensor.create" => (1, &[Data, Dtype, Text], Type::Tensor),
        "tensor.zeros" => (1, &[Shape, Dtype], Type::Tensor),
        "tensor.full" => (2, &[Shape, Number, Dtype], Type::Tensor),
        "tensor.multiply" | "tensor.divide" | "tensor.subtract" => {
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
    let arguments: Vec<_> = args.into_iter().map(|a| a.ir).collect();
    let mut ir =
        json!({"op":format!("call_{}",namespace.value),"function_id":id,"arguments":arguments});
    if let Some((line, column)) = span {
        ir["source_span"] = json!({"line":line,"column":column});
    }
    Ok(Typed { ty, ir })
}
