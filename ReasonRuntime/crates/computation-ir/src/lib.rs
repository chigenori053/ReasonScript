//! `reason-computation-ir/0.1` decoder and basic-block VM.
//!
//! See `AGENTS.md` (repository root) for how this fits into the
//! ReasonScript modernization plan's phase roadmap, and
//! `frontend/computation_ir/` for the Python side this is validated
//! against.

pub mod causal;
pub mod causal_bridge;
pub mod console_dispatch;
pub mod complex_dispatch;
pub mod foundation_dispatch;
mod frame;
pub mod ir;
pub mod input_abi;
pub mod numeric;
pub mod optimizer_dispatch;
pub mod reason_structure;
pub mod reasoning_state;
pub mod relation_dispatch;
pub mod ruo_dispatch;
pub mod state_causality;
pub mod state_trace;
pub mod string_dispatch;
pub mod tensor_dispatch;
pub mod value;
#[cfg(feature = "vision")]
pub mod vision_dispatch;
#[cfg(not(feature = "vision"))]
#[path = "vision_unavailable.rs"]
pub mod vision_dispatch;
pub mod vm;

pub use console_dispatch::ConsoleEvent;
pub use ir::{decode, Program, SCHEMA};
pub use reasonscript_tensor_core::{NumericMode, TensorPolicy};
pub use value::{from_json, to_json, Value};
pub use vm::{RuntimeError, Vm, DEFAULT_MAX_CALL_DEPTH, DEFAULT_MAX_LOOP_ITERATIONS};
