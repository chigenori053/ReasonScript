#![forbid(unsafe_code)]
//! Experimental, host-independent surface frontend. No filesystem, VM or fallback.
mod execution;
pub use execution::{execution_request, request};
mod inline;
mod ir;
mod lexer;
mod namespace;
mod parser;
mod resolve;
pub use lexer::{tokenize, Kind, Token};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Diagnostic {
    /// Zero-based source position for compile_sources diagnostics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_index: Option<usize>,
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub line: usize,
    pub column: usize,
}

impl Diagnostic {
    pub fn new(code: &'static str, message: impl Into<String>, line: usize, column: usize) -> Self {
        Self {
            source_index: None,
            code,
            severity: "ERROR",
            message: message.into(),
            line,
            column,
        }
    }
}

/// Returns a raw IR document, never a trusted build record.
pub fn compile(source: &str, optimize: bool) -> Result<serde_json::Value, Diagnostic> {
    let tokens = tokenize(source)?;
    namespace::lower(vec![parser::parse(&tokens)?], optimize, false)
}

/// Link an ordered list of independent source units as a single package.
/// Like the package pipeline, merged ASTs carry no single-source call spans.
pub fn compile_sources(sources: &[&str], optimize: bool) -> Result<serde_json::Value, Diagnostic> {
    if sources.is_empty() {
        return Err(Diagnostic::new(
            "PAR-0001",
            "package has no source files",
            1,
            1,
        ));
    }
    let units = sources
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut tokens = tokenize(s).map_err(|e| Diagnostic {
                source_index: Some(i),
                ..e
            })?;
            for token in &mut tokens {
                token.source_index = Some(i);
            }
            parser::parse(&tokens)
        })
        .collect::<Result<Vec<_>, _>>()?;
    namespace::lower(units, optimize, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_diagnostics_identify_the_original_unit() {
        assert_eq!(compile_sources(&[], false).unwrap_err().code, "PAR-0001");
        let a = "module A {\n}\n";
        for invalid in [
            "\"unfinished",
            "module B {\n",
            "module B {\n import Missing\n}\n",
            a,
        ] {
            let error = compile_sources(&[a, invalid], true).unwrap_err();
            assert_eq!(error.source_index, Some(1), "{error:?}");
        }
    }

    #[test]
    fn importing_a_module_does_not_reexport_its_imports() {
        let library = "module Lib {\n pub fn F() -> int { return 1 }\n}\n";
        let middle = "module Mid {\n import Lib\n pub fn G() -> int { return Lib::F() }\n}\n";
        let app = "module App {\n import Mid\n calculation X {\n result = Mid::F()\n }\n}\n";
        let e = compile_sources(&[app, middle, library], true).unwrap_err();
        assert_eq!((e.code, e.source_index), ("NAM-0003", Some(0)));
    }

    #[test]
    fn positions_distinguish_utf8_scalars_and_utf16() {
        let tokens = tokenize("\"😀\" x\r\ny").unwrap();
        let x = tokens[1];
        assert_eq!(
            (x.start, x.end, x.line, x.column, x.utf16_column),
            (7, 8, 1, 5, 5)
        );
        assert_eq!((tokens[3].line, tokens[3].utf16_column), (2, 0));
    }

    #[test]
    fn malformed_input_has_a_stable_location() {
        let error = tokenize("// ok\n  \"unterminated").unwrap_err();
        assert_eq!((error.code, error.line, error.column), ("LEX-0002", 2, 3));
    }

    #[test]
    fn lower_and_compile_preserve_runtime_failures() {
        let source = "module M {\n calculation C {\n result = (3 + 4) % 0\n }\n}";
        for optimize in [false, true] {
            let ir = compile(source, optimize).unwrap();
            let result = &ir["functions"][0]["blocks"][0]["terminator"]["value"];
            assert_eq!(result["operator"], "Modulo");
            assert_eq!(
                result["left"]["op"],
                if optimize { "const" } else { "binary" }
            );
        }
    }

    #[test]
    fn a_long_dependency_chain_does_not_consume_the_call_stack() {
        let mut source = String::from("module Long {\n");
        for i in 0..1000 {
            source.push_str(&format!("calculation C{i} {{\n result = C{}\n}}\n", i + 1));
        }
        source.push_str("calculation C1000 {\n result = 1\n}\n}");
        let ir = compile(&source, true).unwrap();
        assert_eq!(ir["calculations"][0], "C0");
        assert_eq!(ir["functions"][1000]["id"], "C1000");
    }

    #[test]
    fn inline_expansion_is_bounded() {
        let mut source = String::from(
            "module M {\nfn Twice(x: int) -> int { return x + x }\ncalculation C {\n result = ",
        );
        source.push_str(&"Twice(".repeat(20));
        source.push('1');
        source.push_str(&")".repeat(20));
        source.push_str("\n}\n}");
        assert!(compile(&source, false).is_ok());
        assert_eq!(compile(&source, true).unwrap_err().code, "NATIVE-LIMIT");
    }

    #[test]
    fn forward_calls_are_resolved_without_recursing_through_the_call_graph() {
        let mut source = String::from("module M {\n");
        for i in 0..1000 {
            source.push_str(&format!(
                "fn F{i}(x: int) -> int {{ return F{}(x) }}\n",
                i + 1
            ));
        }
        source.push_str("fn F1000(x: int) -> int { return x }\n}");
        let ir = compile(&source, true).unwrap();
        assert_eq!(
            ir["functions"][0]["blocks"][0]["terminator"]["value"]["name"],
            "x"
        );
    }

    #[test]
    fn nested_control_is_bounded_before_lowering() {
        for depth in [32, 10000] {
            let source = format!(
                "module M {{\nfn F(n: int) -> int {{\n{}return n\n{}return 0\n}}\n}}",
                "if n > 0 {\n".repeat(depth),
                "}\n".repeat(depth)
            );
            let result = compile(&source, true);
            if depth == 32 {
                assert!(result.is_ok(), "{result:?}");
            } else {
                assert_eq!(result.unwrap_err().code, "NATIVE-LIMIT");
            }
        }
    }

    #[test]
    fn branches_that_exit_leave_no_merge_in_optimized_ir() {
        let source =
            "module M {\nfn F(b: bool) -> int {\nif b {\nreturn 1\n} else {\nreturn 0\n}\n}\n}";
        let ir = compile(source, true).unwrap();
        let blocks = ir["functions"][0]["blocks"].as_array().unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["terminator"]["kind"], "branch");
        assert!(blocks[1..]
            .iter()
            .all(|b| b["terminator"]["kind"] == "return"));
    }

    #[test]
    fn nested_annotations_are_bounded() {
        let source = format!(
            "module M {{\nfn F(a: {}int{}) -> int {{ return 1 }}\n}}",
            "[".repeat(10000),
            "]".repeat(10000)
        );
        assert_eq!(compile(&source, true).unwrap_err().code, "NATIVE-LIMIT");
    }

    #[test]
    fn collection_helpers_are_private_and_emitted_once() {
        let source =
            "module M {\ncalculation C {\nlet a = map {\n1: 5\n}\nresult = a[1] + a[1]\n}\n}";
        let ir = compile(source, true).unwrap();
        let functions = ir["functions"].as_array().unwrap();
        let ids: Vec<_> = functions
            .iter()
            .map(|f| f["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "C",
                "fn.__native.collections::pair",
                "fn.__native.collections::keys"
            ]
        );
        let block = &functions[0]["blocks"][0];
        assert_eq!(block["instructions"][0]["expr"]["native_collection"], true);
        for side in ["left", "right"] {
            assert_eq!(
                block["terminator"]["value"][side]["collection"]["native_collection"],
                true
            );
        }
        assert_eq!(ir["input_abi"]["entries"], serde_json::json!({}));
        assert_eq!(ir["calculations"], serde_json::json!(["C"]));
    }
}
