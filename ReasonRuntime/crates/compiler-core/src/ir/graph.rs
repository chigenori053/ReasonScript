//! Lower evidence summaries and stable relation sorting to the existing VM ABI.
use super::{Context, Type, Typed};
use crate::{Diagnostic, Token};
use serde_json::json;

impl Context<'_, '_> {
    pub(super) fn graph_call(
        &self,
        ns: Token,
        method: Token,
        args: Vec<Typed>,
        span: Option<(usize, usize)>,
    ) -> Result<Typed, Diagnostic> {
        let (ty, mut ir) = match (ns.value, method.value) {
            ("graph", "summarize") => {
                if args.len() != 7 {
                    return Err(method.error("GRAPH-002", "graph.summarize expects 7 arguments"));
                }
                for (i, arg) in args.iter().enumerate() {
                    let valid = match i {
                        0 | 1 => matches!(arg.ty, Type::Array(_)),
                        2 => Type::Array(Type::Int.into()).accepts(&arg.ty),
                        _ => Type::Int.accepts(&arg.ty),
                    };
                    if !valid {
                        return Err(method.error(
                            "GRAPH-003",
                            format!("invalid graph.summarize argument {}", i + 1),
                        ));
                    }
                }
                (
                    Type::GraphSummary,
                    json!({"op":"call_foundation","function_id":"graph.summarize"}),
                )
            }
            ("relation", "sort_by") => {
                let [rows, key, descending] = args.as_slice() else {
                    return Err(method.error("REL-002", "relation.sort_by expects 3 arguments"));
                };
                let Type::Array(item) = &rows.ty else {
                    return Err(method.error("REL-003", "expected array of records"));
                };
                let Some(field) = key.ir["value"]
                    .as_str()
                    .filter(|_| key.ir["op"] == "const" && key.ty == Type::String)
                else {
                    return Err(method.error("REL-003", "expected string literal sort key"));
                };
                if let Type::Named(name) = item.as_ref() {
                    if !self
                        .records
                        .get(name.as_ref())
                        .is_some_and(|r| r.fields.iter().any(|(t, _)| t.value == field))
                    {
                        return Err(method.error("REL-003", format!("unknown sort field {field}")));
                    }
                } else if **item != Type::Unknown {
                    return Err(method.error("REL-003", "expected array of records"));
                }
                Type::Bool.require(&descending.ty, method, "REL-003", "descending flag")?;
                (
                    rows.ty.clone(),
                    json!({"op":"call_relation","function_id":"relation.sort_by"}),
                )
            }
            _ => {
                return Err(method.error(
                    "NATIVE-UNSUPPORTED",
                    format!("unsupported function: {}.{}", ns.value, method.value),
                ))
            }
        };
        ir["arguments"] = args.into_iter().map(|a| a.ir).collect();
        if let Some((line, column)) = span {
            ir["source_span"] = json!({"line":line,"column":column});
        }
        Ok(Typed { ty, ir })
    }
}
