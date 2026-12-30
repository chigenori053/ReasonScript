//! Source-order child cursor shared by layout, validation and execution.
//! Wide argument lists are advanced one element at a time.
use super::Expr;

pub(crate) enum Children<'a> {
    Fixed(Option<&'a Expr>, Option<&'a Expr>),
    List(Option<&'a Expr>, std::slice::Iter<'a, Expr>),
    Fields(std::collections::btree_map::Values<'a, String, Expr>),
}

impl<'a> Iterator for Children<'a> {
    type Item = &'a Expr;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Fixed(a, b) => a.take().or_else(|| b.take()),
            Self::List(first, rest) => first.take().or_else(|| rest.next()),
            Self::Fields(fields) => fields.next(),
        }
    }
}

impl Expr {
    pub(crate) fn children(&self) -> Children<'_> {
        use Children::*;
        match self {
            Self::Local { .. }
            | Self::Const { .. }
            | Self::ArrayBuilder { .. }
            | Self::EnumValue { .. }
            | Self::OptionalNone { .. } => Fixed(None, None),
            Self::Unary { operand, .. }
            | Self::Member {
                object: operand, ..
            }
            | Self::CallCast {
                argument: operand, ..
            }
            | Self::OptionalSome { value: operand, .. }
            | Self::Assert {
                condition: operand, ..
            } => Fixed(Some(operand), None),
            Self::Binary { left, right, .. }
            | Self::Comparison { left, right, .. }
            | Self::Logical { left, right, .. }
            | Self::CallArrayConcat { left, right, .. }
            | Self::Index {
                collection: left,
                index: right,
                ..
            }
            | Self::CallArrayAppend {
                collection: left,
                item: right,
                ..
            }
            | Self::CallArrayPrepend {
                collection: left,
                item: right,
                ..
            }
            | Self::AssertEq {
                actual: left,
                expected: right,
                ..
            }
            | Self::RelationFilter {
                source: left,
                predicate: right,
                ..
            } => Fixed(Some(left), Some(right)),
            Self::Array {
                elements: arguments,
                ..
            }
            | Self::CallTensor { arguments, .. }
            | Self::CallVision { arguments, .. }
            | Self::CallRuo { arguments, .. }
            | Self::CallOptimizer { arguments, .. }
            | Self::CallRelation { arguments, .. }
            | Self::CallSemanticEvent { arguments, .. }
            | Self::CallReasoning { arguments, .. }
            | Self::CallString { arguments, .. }
            | Self::CallFoundation { arguments, .. }
            | Self::CallConsole { arguments, .. }
            | Self::CallFunction { arguments, .. } => List(None, arguments.iter()),
            Self::CallArrayBuilder {
                builder, arguments, ..
            } => List(Some(builder), arguments.iter()),
            Self::Struct { fields, .. } => Fields(fields.values()),
        }
    }
}

#[cfg(feature = "gpu")]
impl Expr {
    /// GPU admission walks the same IR before evaluation. Keep this walk
    /// independent of native recursion too, including for rejected plans.
    pub(crate) fn all_nodes(&self, accept: impl Fn(&Expr) -> bool) -> bool {
        let mut pending = vec![self];
        while let Some(node) = pending.pop() {
            if !accept(node) {
                return false;
            }
            pending.extend(node.children());
        }
        true
    }
}
