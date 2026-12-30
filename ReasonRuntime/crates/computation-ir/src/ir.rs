//! Decoder for `reason-computation-ir/0.2` JSON documents, as produced by
//! `frontend.computation_ir.lowering.lower_program` on the Python side.
//!
//! Field names and shapes here must stay in lockstep with
//! `frontend/computation_ir/schema.py` and `lowering.py` -- this is the
//! Rust side of the "Python frontend generates canonical JSON, Rust reads
//! it" transfer rule from the modernization plan (section 6).
//!
//! 0.2 adds `enum`, `optional` (`some(...)`/`none`), and `match` as tagged
//! values with real pattern matching (Phase 1 of the enum/optional/match
//! unification plan): the `EnumValue`/`OptionalSome`/`OptionalNone` `Expr`
//! variants, and the `Match` `Terminator` variant together with the
//! `Pattern` vocabulary consumed by its `arms` -- see `schema.py`'s
//! `PATTERN_KINDS` for the shared shape.

use std::cell::Cell;
use std::collections::BTreeMap;

use serde::Deserialize;

pub const RUNTIME_ABI: &str = "reasonscript-runtime/1.0";

pub const SCHEMA: &str = "reason-computation-ir/0.2";

/// Frame slot of a node that names a variable before the VM assigns one
/// (see `crate::frame`). Slots are runtime-only and never serialized.
pub const UNRESOLVED_SLOT: u32 = u32::MAX;

fn unresolved_slot() -> Cell<u32> {
    Cell::new(UNRESOLVED_SLOT)
}

#[derive(Debug, Deserialize)]
pub struct Program {
    pub schema: String,
    #[serde(default)]
    pub runtime_abi: Option<String>,
    #[serde(default)]
    pub input_abi: Option<serde_json::Value>,
    #[serde(default)]
    pub package: Option<String>,
    pub calculations: Vec<String>,
    pub functions: Vec<Function>,
    #[serde(default)]
    pub reason_object_bindings: Vec<ReasonObjectBinding>,
    #[serde(default)]
    pub reasoning_bindings: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
pub struct ReasonObjectBinding {
    pub name: String,
    pub source_path: String,
    #[serde(default)]
    pub expected_object_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Function {
    pub id: String,
    pub parameters: Vec<String>,
    pub entry_block: String,
    pub blocks: Vec<Block>,
}

#[derive(Debug, Deserialize)]
pub struct Block {
    pub id: String,
    pub instructions: Vec<Instruction>,
    pub terminator: Terminator,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op")]
pub enum Instruction {
    #[serde(rename = "assign")]
    Assign {
        target: String,
        expr: Expr,
        #[serde(skip, default = "unresolved_slot")]
        target_slot: Cell<u32>,
    },
    #[serde(rename = "index_assign")]
    IndexAssign {
        collection: Expr,
        index: Expr,
        expr: Expr,
    },
    #[serde(rename = "field_assign")]
    FieldAssign {
        object: Expr,
        member: String,
        expr: Expr,
    },
    #[serde(rename = "expr")]
    Expr { expr: Expr },
    #[serde(rename = "trace_loop_start")]
    TraceLoopStart {
        loop_id: String,
        counter: String,
        #[serde(skip, default = "unresolved_slot")]
        counter_slot: Cell<u32>,
    },
    #[serde(rename = "trace_loop_end")]
    TraceLoopEnd {
        loop_id: String,
        break_triggered: bool,
        continue_triggered: bool,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
pub enum Terminator {
    #[serde(rename = "jump")]
    Jump { target: String },
    #[serde(rename = "branch")]
    Branch {
        condition: Expr,
        then: String,
        #[serde(rename = "else")]
        else_target: String,
    },
    #[serde(rename = "result")]
    Result { value: Expr },
    #[serde(rename = "return")]
    Return { value: Expr },
    #[serde(rename = "trap")]
    Trap { code: String, message: String },
    #[serde(rename = "match")]
    Match { subject: Expr, arms: Vec<MatchArm> },
}

#[derive(Debug, Deserialize)]
pub struct MatchArm {
    pub pattern: Pattern,
    #[serde(default)]
    pub guard: Option<Expr>,
    pub target: String,
}

/// Pattern vocabulary for a `match` terminator's `arms`, mirroring
/// `schema.py`'s `PATTERN_KINDS` and `lowering.py`'s `_lower_pattern`.
///
/// `Wildcard` covers both `_` and `default` (both match unconditionally,
/// no binding); `Binding` covers both a bare identifier pattern and a
/// struct shorthand/rename binding (both match unconditionally and bind
/// `name`). `OptionalSome` always carries a nested `pattern`, unifying
/// the simple `Some(x)`/`Some(_)` forms and `Some(<nested pattern>)` into
/// one shape.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
pub enum Pattern {
    #[serde(rename = "wildcard")]
    Wildcard,
    #[serde(rename = "binding")]
    Binding { name: String },
    #[serde(rename = "literal")]
    Literal {
        value_kind: String,
        value: serde_json::Value,
    },
    #[serde(rename = "range")]
    Range {
        lower: serde_json::Value,
        upper: serde_json::Value,
        lower_inclusive: bool,
        upper_inclusive: bool,
    },
    #[serde(rename = "enum_value")]
    EnumValue {
        enum_name: String,
        variant_name: String,
    },
    #[serde(rename = "optional_some")]
    OptionalSome { pattern: Box<Pattern> },
    #[serde(rename = "optional_none")]
    OptionalNone,
    #[serde(rename = "struct")]
    Struct {
        type_name: String,
        fields: BTreeMap<String, Pattern>,
    },
    #[serde(rename = "or")]
    Or { alternatives: Vec<Pattern> },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op")]
pub enum Expr {
    #[serde(rename = "const")]
    Const {
        kind: String,
        value: serde_json::Value,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "local")]
    Local {
        name: String,
        #[serde(skip, default = "unresolved_slot")]
        slot: Cell<u32>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "array")]
    Array {
        elements: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "struct")]
    Struct {
        type_name: String,
        fields: BTreeMap<String, Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "unary")]
    Unary {
        operator: String,
        operand: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "binary")]
    Binary {
        operator: String,
        left: Box<Expr>,
        right: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "comparison")]
    Comparison {
        operator: String,
        left: Box<Expr>,
        right: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "logical")]
    Logical {
        operator: String,
        left: Box<Expr>,
        right: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "index")]
    Index {
        collection: Box<Expr>,
        index: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "member")]
    Member {
        object: Box<Expr>,
        member: String,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_tensor")]
    CallTensor {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_vision")]
    CallVision {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_ruo")]
    CallRuo {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_optimizer")]
    CallOptimizer {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_relation")]
    CallRelation {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "relation_filter")]
    RelationFilter {
        source: Box<Expr>,
        binding: String,
        #[serde(skip, default = "unresolved_slot")]
        binding_slot: Cell<u32>,
        predicate: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "array_builder")]
    ArrayBuilder {
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_array_builder")]
    CallArrayBuilder {
        builder: Box<Expr>,
        method: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_semantic_event")]
    CallSemanticEvent {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_reasoning")]
    CallReasoning {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_array_append")]
    CallArrayAppend {
        collection: Box<Expr>,
        item: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_array_prepend")]
    CallArrayPrepend {
        collection: Box<Expr>,
        item: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_array_concat")]
    CallArrayConcat {
        left: Box<Expr>,
        right: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_string")]
    CallString {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    /// `math.*`, `sequence.*`, `serialize.*`, and `artifact.*` calls.
    #[serde(rename = "call_foundation")]
    CallFoundation {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_console")]
    CallConsole {
        function_id: String,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_function")]
    CallFunction {
        name: String,
        #[serde(default)]
        native_collection: bool,
        arguments: Vec<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "call_cast")]
    CallCast {
        name: String,
        argument: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "enum_value")]
    EnumValue {
        enum_name: String,
        variant_name: String,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "optional_some")]
    OptionalSome {
        value: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "optional_none")]
    OptionalNone {
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "assert")]
    Assert {
        condition: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
    #[serde(rename = "assert_eq")]
    AssertEq {
        actual: Box<Expr>,
        expected: Box<Expr>,
        #[serde(default)]
        source_span: Option<serde_json::Value>,
    },
}

#[path = "expr_children.rs"]
mod expr_children;
pub(crate) use expr_children::Children;

impl Expr {
    pub fn source_span(&self) -> Option<&serde_json::Value> {
        match self {
            Expr::Const { source_span, .. }
            | Expr::Local { source_span, .. }
            | Expr::Array { source_span, .. }
            | Expr::Struct { source_span, .. }
            | Expr::Unary { source_span, .. }
            | Expr::Binary { source_span, .. }
            | Expr::Comparison { source_span, .. }
            | Expr::Logical { source_span, .. }
            | Expr::Index { source_span, .. }
            | Expr::Member { source_span, .. }
            | Expr::CallTensor { source_span, .. }
            | Expr::CallVision { source_span, .. }
            | Expr::CallRuo { source_span, .. }
            | Expr::CallOptimizer { source_span, .. }
            | Expr::CallRelation { source_span, .. }
            | Expr::RelationFilter { source_span, .. }
            | Expr::ArrayBuilder { source_span, .. }
            | Expr::CallArrayBuilder { source_span, .. }
            | Expr::CallSemanticEvent { source_span, .. }
            | Expr::CallReasoning { source_span, .. }
            | Expr::CallArrayAppend { source_span, .. }
            | Expr::CallArrayPrepend { source_span, .. }
            | Expr::CallArrayConcat { source_span, .. }
            | Expr::CallString { source_span, .. }
            | Expr::CallFoundation { source_span, .. }
            | Expr::CallConsole { source_span, .. }
            | Expr::CallFunction { source_span, .. }
            | Expr::CallCast { source_span, .. }
            | Expr::EnumValue { source_span, .. }
            | Expr::OptionalSome { source_span, .. }
            | Expr::OptionalNone { source_span, .. }
            | Expr::Assert { source_span, .. }
            | Expr::AssertEq { source_span, .. } => source_span.as_ref(),
        }
    }
}

pub fn decode(source: &str) -> Result<Program, serde_json::Error> {
    let program: Program = serde_json::from_str(source)?;
    // 0.1 remains the explicitly supported pre-enum wire format.
    if !matches!(
        program.schema.as_str(),
        SCHEMA | "reason-computation-ir/0.1"
    ) {
        return Err(<serde_json::Error as serde::de::Error>::custom(
            "unsupported computation IR schema",
        ));
    }
    if program
        .runtime_abi
        .as_deref()
        .is_some_and(|abi| abi != RUNTIME_ABI)
    {
        return Err(<serde_json::Error as serde::de::Error>::custom(
            "incompatible runtime ABI",
        ));
    }
    Ok(program)
}
