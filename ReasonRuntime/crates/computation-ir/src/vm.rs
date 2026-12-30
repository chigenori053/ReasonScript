//! Basic-block VM: executes `reason-computation-ir/0.1` Functions.
//!
//! Deliberately mirrors `frontend/computation_ir/interpreter.py`
//! instruction-for-instruction (same block-walk loop, same per-block
//! visit-count loop guard, same RT-* error codes). `call_tensor` is
//! dispatched to `crate::tensor_dispatch`, which forwards to
//! `reasonscript_tensor_core` for all 65 frozen Tensor Standard Functions,
//! including autograd and Tensor trace/metadata collection.
//! Vision and Reason Object calls are dispatched in-process to their Rust
//! libraries; no per-operation subprocess bridge remains on this path.

#[path = "checkpoint.rs"]
pub(crate) mod checkpoint;
#[path = "managed_memory.rs"]
pub(crate) mod managed_memory;
#[path = "trace_file.rs"]
pub mod trace_file;
#[path = "trace_response.rs"]
mod trace_response;
#[cfg(feature = "gpu")]
#[path = "training_loop.rs"]
mod training_loop;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::future::{poll_fn, Future};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::causal_bridge::{
    project as project_causal, CausalBridgeProjection, CausalObservationSource,
};
use crate::frame::{layout_function, Frame, SlotLayout};
use crate::ir::{Expr, Function, Instruction, Pattern, Program, Terminator};
use crate::reason_structure::{
    ExecutableKind, ExecutableMode, ReasonStructure, ReasonUnitMode, ReasonUnitSource,
    TerminalStatus,
};
use crate::reasoning_state::{ReasoningStateMode, ReasoningStateTrace};
use crate::state_causality::{StateCausalityMode, StateCausalityTrace};
use crate::state_trace::{TraceConfig, TraceMode, TraceState};
use crate::value::{from_json, to_json, RuntimeReasonObject, StructValue, Value};

#[derive(Debug)]
pub struct RuntimeError {
    pub code: String,
    pub message: String,
    pub source_location: Option<serde_json::Value>,
}

impl RuntimeError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        RuntimeError {
            code: code.to_string(),
            message: message.into(),
            source_location: None,
        }
    }

    fn with_source_location(mut self, source_location: Option<&serde_json::Value>) -> Self {
        if self.source_location.is_none() {
            self.source_location = source_location.cloned();
        }
        self
    }
}

pub enum Outcome {
    Result(Value),
    Return(Value),
    NoValue,
}

/// Compiler/runtime contract defaults (Phase 4, "制御された再帰"):
/// overridable per request via `context.limits.max_call_depth` /
/// `max_loop_iterations`, same mechanism as the Tensor policy limits.
pub const DEFAULT_MAX_LOOP_ITERATIONS: u64 = 10_000;
pub const DEFAULT_MAX_CALL_DEPTH: u32 = 128;

/// A `Function` with its block layout resolved once at VM construction,
/// so the block-walk loop indexes blocks, successor targets, and loop-guard
/// counters by position instead of hashing block-id strings on every call,
/// visit, and jump.
struct PreparedFunction<'a> {
    function: &'a Function,
    layout: Rc<SlotLayout>,
    /// Frame slot of each parameter, in declaration order.
    parameter_slots: Vec<u32>,
    /// Index into `function.blocks`; `None` when the entry id is unknown.
    entry: Option<usize>,
    /// Per block, the terminator's successor indices in declaration order
    /// (`jump` target; `branch` then/else; `match` arm targets), `None`
    /// for an unknown id so the jump still reports IR-EXEC-006.
    successors: Vec<Vec<Option<usize>>>,
    traceable: bool,
}

impl<'a> PreparedFunction<'a> {
    fn new(function: &'a Function) -> Self {
        // Last block wins on a duplicate id, as with the former per-call
        // `HashMap` collect.
        let index: HashMap<&str, usize> = function
            .blocks
            .iter()
            .enumerate()
            .map(|(position, block)| (block.id.as_str(), position))
            .collect();
        let successors = function
            .blocks
            .iter()
            .map(|block| {
                let targets: Vec<&str> = match &block.terminator {
                    Terminator::Jump { target } => vec![target],
                    Terminator::Branch {
                        then, else_target, ..
                    } => vec![then, else_target],
                    Terminator::Match { arms, .. } => {
                        arms.iter().map(|arm| arm.target.as_str()).collect()
                    }
                    _ => Vec::new(),
                };
                targets
                    .into_iter()
                    .map(|target| index.get(target).copied())
                    .collect()
            })
            .collect();
        let traceable = function.blocks.iter().any(|block| {
            block
                .instructions
                .iter()
                .any(|instruction| matches!(instruction, Instruction::TraceLoopStart { .. }))
        });
        let layout = layout_function(function);
        let parameter_slots = function
            .parameters
            .iter()
            .map(|name| layout.slot_of(name).expect("parameters are laid out first"))
            .collect();
        PreparedFunction {
            function,
            layout: Rc::new(layout),
            parameter_slots,
            entry: index.get(function.entry_block.as_str()).copied(),
            successors,
            traceable,
        }
    }
}

/// One-way signal. Give each execution its own token. The sender can live
/// on a different thread; VM state never leaves the executor thread.
#[derive(Clone, Default)]
pub struct CancellationToken(Arc<AtomicBool>, Arc<AtomicBool>);

impl CancellationToken {
    pub fn request_pause(&self) {
        self.1.store(true, Ordering::Relaxed);
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Default)]
pub(crate) struct ExecutionControl {
    token: Option<CancellationToken>,
    timeout: Option<Duration>,
    started: Cell<Option<Instant>>,
    elapsed: Cell<Duration>,
}

impl ExecutionControl {
    #[inline]
    pub(crate) fn check(&self) -> Result<(), RuntimeError> {
        if self
            .token
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(RuntimeError::new("RT-CANCEL-001", "execution cancelled"));
        }
        if let (Some(start), Some(timeout)) = (self.started.get(), self.timeout) {
            // Compare elapsed durations: adding a large timeout to Instant can overflow.
            if start.elapsed().saturating_add(self.elapsed.get()) >= timeout {
                return Err(RuntimeError::new(
                    "RT-DEADLINE-001",
                    format!("max_execution_ms reached ({} ms)", timeout.as_millis()),
                ));
            }
        }
        Ok(())
    }
}

/// One budget per top-level invocation. Terminators are executable even
/// in empty blocks, so they must be metered separately from legacy metrics.
#[derive(Default)]
struct ExecutionBudget {
    control: ExecutionControl,
    limit: Option<u64>,
    used: Cell<u64>,
    checkpointing: bool,
    memory_limit: Option<u64>,
    peak: Cell<u64>,
    peak_frames: Cell<usize>,
    frame_bytes: Cell<u64>,
}

impl ExecutionBudget {
    fn begin(&self) -> Result<(), RuntimeError> {
        self.control
            .started
            .set(self.control.timeout.map(|_| Instant::now()));
        debug_assert_eq!(self.frame_bytes.get(), 0);
        self.used.set(0);
        self.peak.set(0);
        self.peak_frames.set(0);
        self.control.check()
    }

    #[inline]
    fn charge(&self) -> Result<(), RuntimeError> {
        self.control.check()?;
        if let Some(limit) = self.limit {
            let used = self.used.get();
            if used >= limit {
                return Err(RuntimeError::new(
                    "RT-BUDGET-001",
                    format!("max_vm_instructions exhausted after {used} instructions"),
                ));
            }
            self.used.set(used + 1);
        } else if self.checkpointing {
            self.used.set(self.used.get() + 1);
        }
        Ok(())
    }
}

pub struct Vm<'a> {
    budget: ExecutionBudget,
    checkpoint: RefCell<Option<checkpoint::Session>>,
    // Only the top continuation runs. These slots hand off one call or return.
    pending_call: RefCell<Option<(usize, Env)>>,
    returned: RefCell<Option<Result<Outcome, RuntimeError>>>,
    functions: Vec<PreparedFunction<'a>>,
    function_ids: HashMap<&'a str, usize>,
    /// `fn.<name>` ids keyed by `<name>`, so a call site resolves its
    /// callee without formatting the prefixed id first.
    callable_functions: HashMap<&'a str, usize>,
    max_loop_iterations: u64,
    max_call_depth: u32,
    max_sequence_elements: usize,
    max_artifact_text_bytes: usize,
    #[cfg(feature = "gpu")]
    gpu: Option<crate::gpu::Session>,
    tensors: RefCell<reasonscript_tensor_core::TensorStore>,
    reason_objects: RefCell<HashMap<String, Value>>,
    reasoning_bindings: HashMap<String, Value>,
    loop_trace: RefCell<Vec<serde_json::Value>>,
    loop_frames: RefCell<HashMap<String, Vec<(i64, serde_json::Value)>>>,
    trace_enabled: bool,
    trace_config: TraceConfig,
    trace_states: RefCell<Vec<Option<TraceState>>>,
    trace_file: RefCell<Option<trace_file::TraceFile>>,
    trace_bytes: Cell<usize>,
    trace_suppressed: Cell<bool>,
    trace_event_id: Cell<u64>,
    trace_frame_id: Cell<u64>,
    sampled_tail: RefCell<VecDeque<Option<Sample>>>,
    semantic_events: bool,
    semantic_steps: Cell<u64>,
    vm_instruction_count: Cell<u64>,
    branch_count: Cell<u64>,
    reason_structure: RefCell<ReasonStructure>,
    loop_iterations: Cell<u64>,
    builder_appends: Cell<u64>,
    relation_rows_scanned: Cell<u64>,
    tensor_trace: RefCell<Vec<serde_json::Value>>,
    complex_trace: RefCell<Vec<serde_json::Value>>,
    vision_trace: RefCell<Vec<serde_json::Value>>,
    reasoning_trace: RefCell<Vec<serde_json::Value>>,
    semantic_indices: RefCell<Vec<usize>>,
    shared_trace_bytes: Cell<usize>,
    console_events: RefCell<Vec<crate::console_dispatch::ConsoleEvent>>,
    resource_root: PathBuf,
    filesystem_read: bool,
    filesystem_write: bool,
    backend: String,
    active_frames: RefCell<Vec<Env>>,
    active_calculations: RefCell<Vec<Value>>,
    temporary_roots: RefCell<Vec<Value>>,
}

/// A function frame shared between the running block walk, Tensor root
/// collection (`active_frames`), and relation-filter predicate scopes.
type Env = Rc<RefCell<Frame>>;

struct FrameGuard<'a, 'v> {
    vm: &'a Vm<'v>,
    traced: bool,
    frame_bytes: u64,
}

impl<'a, 'v> FrameGuard<'a, 'v> {
    fn new(vm: &'a Vm<'v>, env: &Env, traceable: bool, blocks: usize) -> Self {
        vm.active_frames.borrow_mut().push(env.clone());
        let traced = matches!(vm.trace_config.mode, TraceMode::Delta | TraceMode::Sampled)
            && !vm.trace_suppressed.get();
        if traced && traceable {
            let mut state = TraceState::new(env.borrow().iter());
            let id = vm.trace_frame_id.get() + 1;
            vm.trace_frame_id.set(id);
            state.frame_id = id;
            vm.trace_states.borrow_mut().push(Some(state));
        } else if traced {
            vm.trace_states.borrow_mut().push(None);
        }
        let frame_bytes = 256 + 8 * blocks as u64;
        vm.budget
            .frame_bytes
            .set(vm.budget.frame_bytes.get() + frame_bytes);
        vm.budget.peak_frames.set(
            vm.budget
                .peak_frames
                .get()
                .max(vm.active_frames.borrow().len()),
        );
        FrameGuard {
            vm,
            traced,
            frame_bytes,
        }
    }
}

impl<'a, 'v> Drop for FrameGuard<'a, 'v> {
    fn drop(&mut self) {
        self.vm.active_frames.borrow_mut().pop();
        self.vm
            .budget
            .frame_bytes
            .set(self.vm.budget.frame_bytes.get() - self.frame_bytes);
        if self.traced {
            self.vm.trace_states.borrow_mut().pop();
        }
    }
}

struct TempRootGuard<'a, 'v> {
    vm: &'a Vm<'v>,
    initial_len: usize,
}

impl<'a, 'v> TempRootGuard<'a, 'v> {
    fn new(vm: &'a Vm<'v>) -> Self {
        let initial_len = vm.temporary_roots.borrow().len();
        TempRootGuard { vm, initial_len }
    }
}

impl<'a, 'v> Drop for TempRootGuard<'a, 'v> {
    fn drop(&mut self) {
        self.vm
            .temporary_roots
            .borrow_mut()
            .truncate(self.initial_len);
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Sample {
    event: serde_json::Value,
    bytes: usize,
    permanent: bool,
}

impl<'a> Vm<'a> {
    pub fn new(program: &'a Program) -> Self {
        Self::with_numeric_mode(
            program,
            reasonscript_tensor_core::NumericMode::CompatReference,
        )
    }

    /// Phase 9: selects `NumericMode::NativeFast` (real `f32` rounding
    /// plus the parallel/rayon op paths in `tensor_dispatch.rs`) instead
    /// of the default `CompatReference`. See `NumericMode`'s own doc
    /// comment for exactly what differs.
    pub fn with_numeric_mode(
        program: &'a Program,
        numeric_mode: reasonscript_tensor_core::NumericMode,
    ) -> Self {
        Self::with_runtime_context(
            program,
            numeric_mode,
            reasonscript_tensor_core::TensorPolicy::default(),
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            true,
            true,
            false,
            "RuntimeReal".to_owned(),
            DEFAULT_MAX_CALL_DEPTH,
            DEFAULT_MAX_LOOP_ITERATIONS,
        )
    }

    /// `max_call_depth`/`max_loop_iterations`: Phase 4 ("制御された再帰")
    /// exposes both as part of the compiler/runtime contract (the
    /// `reasonscript-runtime-request/1.0` protocol's `context.limits`,
    /// same mechanism the Tensor policy limits already use), rather than
    /// only ever being the hardcoded `DEFAULT_MAX_CALL_DEPTH`/
    /// `DEFAULT_MAX_LOOP_ITERATIONS` every caller silently got before.
    #[allow(clippy::too_many_arguments)]
    pub fn with_runtime_context(
        program: &'a Program,
        numeric_mode: reasonscript_tensor_core::NumericMode,
        tensor_policy: reasonscript_tensor_core::TensorPolicy,
        resource_root: PathBuf,
        filesystem_read: bool,
        filesystem_write: bool,
        trace_enabled: bool,
        backend: String,
        max_call_depth: u32,
        max_loop_iterations: u64,
    ) -> Self {
        let functions: Vec<PreparedFunction<'a>> = program
            .functions
            .iter()
            .map(PreparedFunction::new)
            .collect();
        let function_ids: HashMap<&'a str, usize> = program
            .functions
            .iter()
            .enumerate()
            .map(|(position, function)| (function.id.as_str(), position))
            .collect();
        let callable_functions = function_ids
            .iter()
            .filter_map(|(id, &position)| id.strip_prefix("fn.").map(|name| (name, position)))
            .collect();
        let mut tensors = reasonscript_tensor_core::TensorStore::with_numeric_mode(numeric_mode);
        tensors.configure_context(
            tensor_policy,
            resource_root.clone(),
            filesystem_read,
            filesystem_write,
        );
        Vm {
            functions,
            function_ids,
            callable_functions,
            max_loop_iterations,
            budget: ExecutionBudget::default(),
            checkpoint: RefCell::default(),
            pending_call: RefCell::new(None),
            returned: RefCell::new(None),
            max_call_depth: max_call_depth.min(DEFAULT_MAX_CALL_DEPTH),
            max_sequence_elements: crate::foundation_dispatch::DEFAULT_MAX_SEQUENCE_ELEMENTS,
            max_artifact_text_bytes: crate::foundation_dispatch::DEFAULT_MAX_ARTIFACT_TEXT_BYTES,
            #[cfg(feature = "gpu")]
            gpu: None,
            tensors: RefCell::new(tensors),
            reason_objects: RefCell::new(HashMap::new()),
            reasoning_bindings: program
                .reasoning_bindings
                .iter()
                .map(|(name, value)| (name.clone(), Value::String(Rc::from(value.as_str()))))
                .collect(),
            loop_trace: RefCell::new(Vec::new()),
            loop_frames: RefCell::new(HashMap::new()),
            trace_enabled,
            trace_config: TraceConfig {
                mode: if trace_enabled {
                    TraceMode::Delta
                } else {
                    TraceMode::Off
                },
                ..TraceConfig::default()
            },
            trace_states: RefCell::new(Vec::new()),
            trace_file: RefCell::default(),
            trace_bytes: Cell::new(0),
            trace_suppressed: Cell::new(false),
            trace_event_id: Cell::new(0),
            trace_frame_id: Cell::new(0),
            sampled_tail: RefCell::new(VecDeque::new()),
            semantic_events: true,
            semantic_steps: Cell::new(0),
            vm_instruction_count: Cell::new(0),
            branch_count: Cell::new(0),
            reason_structure: RefCell::new(ReasonStructure::default()),
            loop_iterations: Cell::new(0),
            builder_appends: Cell::new(0),
            relation_rows_scanned: Cell::new(0),
            tensor_trace: RefCell::new(Vec::new()),
            complex_trace: RefCell::new(Vec::new()),
            vision_trace: RefCell::new(Vec::new()),
            reasoning_trace: RefCell::new(Vec::new()),
            semantic_indices: RefCell::default(),
            shared_trace_bytes: Cell::default(),
            console_events: RefCell::new(Vec::new()),
            resource_root,
            filesystem_read,
            filesystem_write,
            backend,
            active_frames: RefCell::new(Vec::new()),
            active_calculations: RefCell::new(Vec::new()),
            temporary_roots: RefCell::new(Vec::new()),
        }
    }

    pub fn loop_trace(&self) -> Vec<serde_json::Value> {
        let mut result = self.loop_trace.borrow().clone();
        if self.trace_config.mode == TraceMode::Sampled {
            result.extend(
                self.sampled_tail
                    .borrow()
                    .iter()
                    .flatten()
                    .map(|sample| sample.event.clone()),
            );
            result.sort_by_key(|event| event["event_id"].as_u64().unwrap_or(0));
        }
        result
    }

    /// Time starts at each top-level entry, including typed input admission.
    /// A cancelled token stays cancelled until replaced.
    pub fn configure_execution_control(
        &mut self,
        token: Option<CancellationToken>,
        timeout: Option<Duration>,
    ) {
        self.budget.control = ExecutionControl {
            token,
            timeout,
            started: Cell::new(None),
            elapsed: Cell::default(),
        };
    }

    pub fn configure_memory_budget(&mut self, maximum: Option<u64>) {
        self.budget.memory_limit = maximum;
        self.tensors.get_mut().set_managed_limit(maximum);
    }

    pub fn configure_instruction_budget(&mut self, maximum: Option<u64>) {
        self.budget.limit = maximum;
    }

    pub fn configure_trace(&mut self, config: TraceConfig, semantic_events: bool) {
        self.trace_enabled = config.mode != TraceMode::Off;
        self.trace_config = config;
        self.semantic_events = semantic_events;
    }

    /// Resource limits for `sequence.range` and `artifact.write_text`
    /// (`context.limits.max_sequence_elements` /
    /// `context.limits.max_artifact_text_bytes`).
    pub fn configure_foundation_limits(
        &mut self,
        max_sequence_elements: usize,
        max_artifact_text_bytes: usize,
    ) {
        self.max_sequence_elements = max_sequence_elements;
        self.max_artifact_text_bytes = max_artifact_text_bytes;
    }

    pub fn configure_reason_units(&mut self, mode: ReasonUnitMode) {
        let structure = self.reason_structure.get_mut();
        // Reconfiguration drops obsolete unit payloads. Existing semantic
        // events survive and must reference the replacement pool.
        let mut next = ReasonStructure::new(mode);
        let events = self.reasoning_trace.get_mut();
        for &i in self.semantic_indices.get_mut().iter() {
            let id = events[i]["evidence"].as_u64().unwrap() as usize;
            events[i]["evidence"] = next.pool.intern(&structure.pool.values[id]).into();
        }
        *structure = next;
    }

    pub fn configure_executable_reason_units(&mut self, mode: ExecutableMode) {
        self.reason_structure.borrow_mut().set_executable_mode(mode);
    }

    pub fn configure_reasoning_state(&mut self, mode: ReasoningStateMode) {
        self.reason_structure
            .borrow_mut()
            .set_reasoning_state_mode(mode);
    }

    pub fn configure_state_causality(&mut self, mode: StateCausalityMode) {
        self.reason_structure
            .borrow_mut()
            .set_state_causality_mode(mode);
    }

    pub fn reason_unit_trace(&self) -> serde_json::Value {
        self.reason_structure.borrow().executable_trace()
    }

    pub fn reason_structure_trace(&self) -> serde_json::Value {
        self.reason_structure.borrow().trace()
    }

    pub fn causal_bridge(&self, source: CausalObservationSource) -> CausalBridgeProjection {
        project_causal(&self.reason_structure.borrow(), source)
    }

    pub fn state_causality_trace(&self) -> StateCausalityTrace {
        self.reason_structure.borrow().state_causality_trace()
    }

    pub fn reasoning_state_trace(&self) -> ReasoningStateTrace {
        self.reason_structure.borrow().reasoning_state_trace()
    }

    pub fn trace_diagnostics(&self) -> Vec<serde_json::Value> {
        if self.trace_suppressed.get() {
            vec![
                serde_json::json!({"code": "TRACE-BUDGET-001", "severity": "warning", "category": "runtime.trace", "message": "trace size budget exceeded; further trace recording was disabled; execution continued"}),
            ]
        } else {
            Vec::new()
        }
    }

    pub fn runtime_metrics(&self) -> serde_json::Value {
        let mut metrics = serde_json::json!({
            "loop_iterations": self.loop_iterations.get(),
            "semantic_reasoning_steps": self.semantic_steps.get(),
            "builder_appends": self.builder_appends.get(),
            "builder_full_copies": 0,
            "relation_rows_scanned": self.relation_rows_scanned.get(),
            "trace_bytes": self.trace_bytes.get(),
            "trace_mode": format!("{:?}", self.trace_config.mode).to_lowercase(),
            "vm_instruction_count": self.vm_instruction_count.get(),
            "branch_count": self.branch_count.get(),
        });
        if self.budget.memory_limit.is_some() {
            metrics["peak_managed_bytes"] = self.budget.peak.get().into();
            metrics["peak_call_frames"] = self.budget.peak_frames.get().into();
        }
        if self.budget.limit.is_some() {
            metrics["vm_instructions_charged"] = self.budget.used.get().into();
        }
        if let (Some(target), Some(extra)) = (
            metrics.as_object_mut(),
            self.reason_structure
                .borrow()
                .metrics(self.vm_instruction_count.get())
                .as_object(),
        ) {
            target.extend(extra.clone());
        }
        #[cfg(feature = "gpu")]
        if let Some(session) = &self.gpu {
            metrics["gpu"] = session.metrics();
            metrics["gpu"]["tensor_handles_created"] =
                self.tensors.borrow().handles_created().into();
        }
        metrics
    }

    fn reserve_trace(&self, event: &serde_json::Value) -> Option<usize> {
        if !self.trace_enabled || self.trace_suppressed.get() {
            return None;
        }
        let mut counter = ByteCounter(0);
        serde_json::to_writer(&mut counter, event).ok()?;
        let bytes = counter.0;
        if bytes
            > self
                .trace_config
                .max_bytes
                .saturating_sub(self.trace_bytes.get())
        {
            self.trace_suppressed.set(true);
            return None;
        }
        self.trace_bytes.set(self.trace_bytes.get() + bytes);
        Some(bytes)
    }

    fn trace_assign(&self, name: &str, old: Option<&Value>, value: &Value) {
        if self.trace_suppressed.get() {
            return;
        }
        if let Some(state) = self
            .trace_states
            .borrow_mut()
            .last_mut()
            .and_then(Option::as_mut)
        {
            state.assign(name, old, value);
        }
    }

    fn trace_mutation(&self, owner: &Value, suffix: &[String], old: Option<&Value>, value: &Value) {
        if self.trace_suppressed.get() {
            return;
        }
        for state in self.trace_states.borrow_mut().iter_mut().flatten() {
            state.mutation(owner, suffix, old, value);
        }
    }

    fn semantic_event(
        &self,
        event_type: &str,
        subject: serde_json::Value,
        evidence: serde_json::Value,
        affected: serde_json::Value,
        metadata: serde_json::Value,
        source: ReasonUnitSource,
    ) -> Result<Value, RuntimeError> {
        const TYPES: &[&str] = &[
            "REASON_STATE_CREATED",
            "RU_ACTIVATED",
            "CANDIDATE_GENERATED",
            "CANDIDATE_PRUNED",
            "HYPOTHESIS_CREATED",
            "HYPOTHESIS_VERIFIED",
            "HYPOTHESIS_REJECTED",
            "EVIDENCE_ADDED",
            "STATE_TRANSITION",
            "GOAL_UPDATED",
            "TERMINATION_INFERRED",
        ];
        if !TYPES.contains(&event_type) {
            return Err(RuntimeError::new(
                "REASON-EVENT-001",
                format!("invalid reasoning event: {event_type}"),
            ));
        }
        if source == ReasonUnitSource::LegacyReasoningEvent {
            self.reason_structure
                .borrow_mut()
                .record_legacy_executable(event_type, subject.clone(), evidence.clone())
                .map_err(|code| {
                    RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                })?;
        }
        self.reason_structure
            .borrow_mut()
            .record(event_type, &subject, &evidence);
        self.flush_reasoning()?;
        if !self.semantic_events {
            return Ok(Value::Int(0));
        }
        let step = self.semantic_steps.get() + 1;
        self.semantic_steps.set(step);
        if !self.trace_enabled || self.trace_suppressed.get() {
            return Ok(Value::Int(step as i64));
        }
        let mut event = serde_json::json!({
            "event_id": format!("reason-event-{step}"),
            "reasoning_step_id": step,
            "event_type": event_type,
            "source_ru": null,
            "state_revision": step,
            "subject": subject,
            "evidence": evidence,
            "affected_entities": affected,
            "metadata": metadata,
        });
        if self.retain_inline("reasoning_trace", &event)? {
            // Admission uses the expanded event. Retain only its pool index.
            let id = self.intern_semantic(&evidence);
            self.shared_trace_bytes
                .set(self.shared_trace_bytes.get() + managed_memory::encoded(&evidence) as usize);
            event["evidence"] = id.into();
            let mut events = self.reasoning_trace.borrow_mut();
            self.semantic_indices.borrow_mut().push(events.len());
            events.push(event);
        }
        Ok(Value::Int(step as i64))
    }

    fn retain_state_event(&self, event: serde_json::Value) -> Result<(), RuntimeError> {
        if self.trace_config.mode != TraceMode::Sampled {
            if self.retain_inline("loop_trace", &event)? {
                self.loop_trace.borrow_mut().push(event);
            }
            return Ok(());
        }

        let mut tail = self.sampled_tail.borrow_mut();
        if tail.len() == 100 {
            if let Some(old) = tail.pop_front().flatten() {
                if old.permanent {
                    // Earlier tail decisions are now final. Emit this permanent
                    // sample before any later loop event, even on suppression.
                    self.budget.control.check()?;
                    self.trace_file
                        .borrow_mut()
                        .as_mut()
                        .expect("pending file sample")
                        .append("loop_trace", &old.event, old.bytes)?;
                } else {
                    self.trace_bytes.set(self.trace_bytes.get() - old.bytes);
                }
            }
        }
        let id = event["event_id"].as_u64().unwrap_or(0);
        let permanent = id <= 100 || id % 100 == 0;
        if permanent && (id <= 100 || self.trace_file.borrow().is_none()) {
            if self.retain_inline("loop_trace", &event)? {
                self.loop_trace.borrow_mut().push(event);
            }
            if !self.trace_suppressed.get() {
                tail.push_back(None);
            }
        } else if let Some(bytes) = self.reserve_trace(&event) {
            tail.push_back(Some(Sample {
                event,
                bytes,
                permanent,
            }));
        }
        Ok(())
    }

    fn finish_trace(&self) -> Result<(), RuntimeError> {
        if self.trace_suppressed.get() {
            return Ok(());
        }
        let mut states = self.trace_states.borrow_mut();
        if let Some(state) = states.last_mut().and_then(Option::as_mut) {
            if let Some(mut event) = state.finish() {
                let id = self.trace_event_id.get() + 1;
                self.trace_event_id.set(id);
                event["event_id"] = serde_json::json!(id);
                event["step_id"] = serde_json::json!(id);
                state.previous_event_id = Some(id);
                if self.trace_config.checkpoint_interval > 0
                    && id % self.trace_config.checkpoint_interval == 0
                {
                    event["checkpoint"] = state.checkpoint();
                }
                drop(states);
                self.retain_state_event(event)?;
            }
        }
        Ok(())
    }

    pub fn complex_trace(&self) -> Vec<serde_json::Value> {
        self.complex_trace.borrow().clone()
    }

    pub fn enable_gpu(&mut self) -> Result<(), String> {
        self.configure_gpu(false)
    }

    pub fn configure_gpu(&mut self, automatic: bool) -> Result<(), String> {
        if automatic
            && (!cfg!(feature = "gpu")
                || self.tensors.borrow().numeric_mode()
                    != reasonscript_tensor_core::NumericMode::NativeFast)
        {
            return Ok(());
        }
        if self.tensors.borrow().numeric_mode() != reasonscript_tensor_core::NumericMode::NativeFast
        {
            return Err("GPU requires REASONSCRIPT_NUMERIC_MODE=native-fast".into());
        }
        #[cfg(feature = "gpu")]
        {
            if self.gpu.is_some() {
                return Err("GPU already configured".into());
            }
            self.gpu = Some(crate::gpu::Session::new(automatic)?);
            Ok(())
        }
        #[cfg(not(feature = "gpu"))]
        Err("runtime host built without the gpu feature".into())
    }

    pub fn tensor_trace(&self) -> Vec<serde_json::Value> {
        self.tensor_trace.borrow().clone()
    }

    pub fn tensor_metadata(&self) -> Vec<serde_json::Value> {
        self.tensors.borrow().metadata()
    }

    /// Serialize a calculation result for an explicit process boundary.
    /// Normal host results retain lightweight tensor handles; cluster workers
    /// opt into this representation so a coordinator can consume the actual
    /// Tensor value after the worker process exits.
    pub fn transport_value(&self, value: &Value) -> serde_json::Value {
        match value {
            Value::Tensor(id) => self.tensors.borrow().get(id).map_or_else(
                |_| serde_json::json!({"tensor_id": id.as_ref()}),
                |tensor| {
                    serde_json::json!({
                        "tensor_id": id.as_ref(),
                        "shape": tensor.shape,
                        "dtype": tensor.dtype.name(),
                        "data": tensor.data,
                    })
                },
            ),
            Value::Array(items) => serde_json::Value::Array(
                items
                    .borrow()
                    .iter()
                    .map(|item| self.transport_value(item))
                    .collect(),
            ),
            Value::Struct(value) => {
                let fields = value
                    .fields
                    .borrow()
                    .iter()
                    .map(|(name, item)| (name.clone(), self.transport_value(item)))
                    .collect::<serde_json::Map<_, _>>();
                serde_json::json!({"type": value.type_name, "fields": fields})
            }
            _ => to_json(value),
        }
    }

    pub fn vision_trace(&self) -> Vec<serde_json::Value> {
        self.vision_trace.borrow().clone()
    }

    pub fn reasoning_trace(&self) -> Vec<serde_json::Value> {
        let mut events = self.reasoning_trace.borrow().clone();
        let structure = self.reason_structure.borrow();
        for &i in self.semantic_indices.borrow().iter() {
            let id = events[i]["evidence"].as_u64().unwrap() as usize;
            events[i]["evidence"] = structure.pool.values[id].clone();
        }
        events
    }

    pub fn console_events(&self) -> Vec<crate::console_dispatch::ConsoleEvent> {
        self.console_events.borrow().clone()
    }

    /// Executes every calculation in program order, mirroring
    /// `interpret_program`'s semantics: a calculation whose body falls
    /// off the end without `result =` simply contributes nothing (not an
    /// error), and each calculation's initial environment carries every
    /// prior calculation's result under its own name (matching
    /// `env = dict(calculations)` in both Python evaluators).
    pub fn run_calculations(
        &self,
        program: &Program,
    ) -> Result<Vec<(String, Value)>, RuntimeError> {
        self.budget.begin()?;
        self.initialize_objects(program)?;
        let (start, mut calculations) = self.restore_checkpoint()?;
        *self.active_calculations.borrow_mut() =
            calculations.iter().map(|(_, v)| v.clone()).collect();
        for (index, calculation_id) in program.calculations.iter().enumerate().skip(start) {
            if let Some(c) = self.checkpoint.borrow_mut().as_mut() {
                c.index = index;
            }
            self.budget.control.check()?;
            let function = self
                .function_ids
                .get(calculation_id.as_str())
                .map(|&position| &self.functions[position])
                .ok_or_else(|| {
                    RuntimeError::new(
                        "RT-CALL-001",
                        format!("unknown calculation: {calculation_id}"),
                    )
                })?;
            let mut frame = Frame::new(function.layout.clone());
            for (name, value) in &calculations {
                frame.insert(name, value.clone());
            }
            for (name, value) in self
                .reasoning_bindings
                .iter()
                .chain(self.reason_objects.borrow().iter())
            {
                frame.insert(name, value.clone());
            }
            let env = Rc::new(RefCell::new(frame));
            match self.run_function(function, env)? {
                Outcome::Result(value) => {
                    self.active_calculations.borrow_mut().push(value.clone());
                    if let Some(c) = self.checkpoint.borrow_mut().as_mut() {
                        c.names.push(calculation_id.clone());
                    }
                    calculations.push((calculation_id.clone(), value));
                }
                Outcome::NoValue => {}
                Outcome::Return(_) => {
                    return Err(RuntimeError::new(
                        "IR-EXEC-005",
                        format!("calculation {calculation_id} used return instead of result"),
                    ))
                }
            }
            // A calculation boundary is not a tensor ownership boundary:
            // optimizer/autograd state can still retain handles referenced by
            // subsequent calculations.  The VM owns one fresh TensorStore per
            // program run, so defer collection until that store is dropped.
        }
        self.budget.control.check()?;
        Ok(calculations)
    }

    /// The request host constructs a fresh VM for each execution.
    pub fn run_entry(
        &self,
        program: &Program,
        entry: &str,
        inputs: &serde_json::Value,
    ) -> Result<Vec<(String, Value)>, RuntimeError> {
        self.run_entry_with_limits(
            program,
            entry,
            inputs,
            crate::input_abi::InputLimits::default(),
        )
    }

    pub fn run_entry_with_limits(
        &self,
        program: &Program,
        entry: &str,
        inputs: &serde_json::Value,
        limits: crate::input_abi::InputLimits,
    ) -> Result<Vec<(String, Value)>, RuntimeError> {
        self.budget.begin()?;
        self.active_calculations.borrow_mut().clear();
        let (id, values) = crate::input_abi::arguments_with_budget(
            program,
            entry,
            inputs,
            limits,
            self.budget.memory_limit,
            &self.budget.control,
        )?;
        self.budget.control.check()?;
        let function = self
            .function_ids
            .get(id.as_str())
            .map(|&position| &self.functions[position])
            .ok_or_else(|| RuntimeError::new("RTH-INPUT-001", "unknown input entry"))?;
        let parameters = &function.function.parameters;
        if parameters.len() != values.len()
            || parameters.iter().any(|name| !values.contains_key(name))
        {
            return Err(RuntimeError::new(
                "RTH-INPUT-001",
                "input layout does not match function parameters",
            ));
        }
        self.initialize_objects(program)?;
        self.restore_checkpoint()?;
        let mut frame = Frame::new(function.layout.clone());
        for (name, value) in values {
            frame.insert(&name, value);
        }
        for (name, value) in self
            .reasoning_bindings
            .iter()
            .chain(self.reason_objects.borrow().iter())
        {
            frame.insert(name, value.clone());
        }
        let env = Rc::new(RefCell::new(frame));
        match self.run_function(function, env)? {
            Outcome::Return(value) | Outcome::Result(value) => Ok(vec![(id, value)]),
            Outcome::NoValue => Err(RuntimeError::new(
                "RT-CALL-004",
                "input entry returned no value",
            )),
        }
    }

    fn initialize_objects(&self, program: &Program) -> Result<(), RuntimeError> {
        let mut object_bindings = HashMap::new();
        if !program.reason_object_bindings.is_empty() && !self.filesystem_read {
            return Err(RuntimeError::new(
                "RUO-N2-007",
                "filesystem_read capability is required",
            ));
        }
        for binding in &program.reason_object_bindings {
            let source = Path::new(&binding.source_path);
            if source.is_absolute()
                || source.components().any(|part| {
                    matches!(
                        part,
                        Component::ParentDir | Component::RootDir | Component::Prefix(_)
                    )
                })
            {
                return Err(RuntimeError::new(
                    "RUO-N2-006",
                    "Object path escapes resource root",
                ));
            }
            let canonical_root = std::fs::canonicalize(&self.resource_root).map_err(|error| {
                RuntimeError::new("RUO-N2-013", format!("Object load failed: {error}"))
            })?;
            let resolved = std::fs::canonicalize(canonical_root.join(source)).map_err(|error| {
                RuntimeError::new("RUO-N2-013", format!("Object load failed: {error}"))
            })?;
            if !resolved.starts_with(&canonical_root) {
                return Err(RuntimeError::new(
                    "RUO-N2-006",
                    "Object path escapes resource root",
                ));
            }
            let object = reasonscript_native_reasonunit_runtime::load_ruo(&resolved)
                .map_err(|error| RuntimeError::new(&error.code, error.message))?;
            if let Some(expected) = &binding.expected_object_id {
                if object.object_id.as_str() != expected {
                    return Err(RuntimeError::new(
                        "RUO-N2-013",
                        "expected Object ID assertion failed",
                    ));
                }
            }
            object_bindings.insert(
                binding.name.clone(),
                Value::ReasonObject(Rc::new(RuntimeReasonObject {
                    object: RefCell::new(object),
                    source_path: resolved,
                    resource_root: self.resource_root.clone(),
                    filesystem_write: self.filesystem_write,
                })),
            );
        }
        *self.reason_objects.borrow_mut() = object_bindings;
        Ok(())
    }

    /// Keep in-flight operands alive across calls. Without a memory budget
    /// only potential Tensor roots need tracking.
    fn push_temporary_root(&self, value: &Value) {
        if self.budget.memory_limit.is_some()
            || matches!(
                value,
                Value::Tensor(_)
                    | Value::Array(_)
                    | Value::ArrayBuilder(_)
                    | Value::Struct(_)
                    | Value::Optional(Some(_))
            )
        {
            self.temporary_roots.borrow_mut().push(value.clone());
        }
    }

    /// The only scheduler for user calls. Each pinned continuation owns its
    /// PC, visit counters, locals, in-flight expressions and cleanup guards.
    /// A caller never polls its child, including during error propagation.
    fn run_function(
        &self,
        entry: &PreparedFunction<'a>,
        env: Env,
    ) -> Result<Outcome, RuntimeError> {
        let mut stack = vec![Box::pin(self.run_frame(entry, env, 0))];
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            let top = stack.last_mut().expect("root frame");
            match top.as_mut().poll(&mut cx) {
                Poll::Pending => {
                    let (index, env) = self.pending_call.take().expect("only calls suspend");
                    let depth = stack.len() as u32;
                    stack.push(Box::pin(self.run_frame(&self.functions[index], env, depth)));
                }
                Poll::Ready(result) => {
                    stack.pop();
                    if self.budget.checkpointing {
                        self.discard_frames(stack.len());
                    }
                    if stack.is_empty() {
                        if result.is_ok() {
                            self.budget.control.check()?;
                        }
                        return result;
                    }
                    self.returned.replace(Some(result));
                }
            }
        }
    }

    async fn run_frame(
        &self,
        prepared: &PreparedFunction<'a>,
        owned_env: Env,
        call_depth: u32,
    ) -> Result<Outcome, RuntimeError> {
        self.budget.control.check()?;
        let env = &owned_env;
        let function = prepared.function;
        let position = if self.budget.checkpointing {
            self.restore_frame(prepared, env)?
        } else {
            None
        };
        let _frame_guard = FrameGuard::new(self, env, prepared.traceable, function.blocks.len());
        self.check_memory(None)?;
        let loop_limit_exceeded = || {
            RuntimeError::new(
                "RT-LOOP-001",
                format!(
                    "loop iteration limit exceeded: {}",
                    self.max_loop_iterations
                ),
            )
        };
        let Some(mut current) = prepared.entry else {
            // The entry visit is counted before the block is resolved.
            if self.max_loop_iterations == 0 {
                return Err(loop_limit_exceeded());
            }
            return Err(unknown_block(&function.entry_block));
        };
        let mut visits = vec![0_u64; function.blocks.len()];
        let mut cursor = None;
        if let Some(pos) = position {
            current = pos.block;
            visits = pos.visits;
            cursor = Some(pos.instruction);
            self.trace_frame_id.set(pos.frame_id);
            if let Some(state) = self.trace_states.borrow_mut().last_mut() {
                if let (Some(new), Some(mut saved)) = (state.as_mut(), pos.trace) {
                    saved.restore_aliases(new);
                    *new = saved;
                }
            }
        }
        #[cfg(feature = "gpu")]
        let mut next_segment = None;
        loop {
            self.budget.control.check()?;
            if cursor.is_none() {
                visits[current] += 1;
            }
            if visits[current] > self.max_loop_iterations {
                return Err(loop_limit_exceeded());
            }
            let block = &function.blocks[current];
            let successors = &prepared.successors[current];
            #[cfg(feature = "gpu")]
            let mut compiled = if (visits[current] == 1 || next_segment == Some(current))
                && !self.budget.checkpointing
                && self.budget.limit.is_none()
                && self.budget.memory_limit.is_none()
                && self.budget.control.timeout.is_none()
                && !self.trace_enabled
                && self.gpu.as_ref().is_some_and(|s| s.can_compile())
            {
                training_loop::recognize(prepared, current, env, &visits, self.max_loop_iterations)
            } else {
                None
            };
            #[cfg(feature = "gpu")]
            if let Some(ref mut plan) = compiled {
                self.gpu.as_ref().unwrap().capture(
                    plan.first,
                    plan.count,
                    plan.parameters,
                    std::mem::take(&mut plan.samplers),
                    std::mem::take(&mut plan.offsets),
                )?;
            }
            for (ip, instruction) in block
                .instructions
                .iter()
                .enumerate()
                .skip(cursor.take().unwrap_or_default())
            {
                let continuing =
                    self.budget.checkpointing && self.pause_at(current, ip, &visits)?;
                if !continuing {
                    self.budget.charge()?;
                    self.vm_instruction_count
                        .set(self.vm_instruction_count.get() + 1);
                }
                #[cfg(feature = "gpu")]
                if let Some(gpu) = &self.gpu {
                    gpu.begin(instruction)?;
                }
                if let Err(error) = self.execute_instruction(instruction, env, call_depth).await {
                    #[cfg(feature = "gpu")]
                    if let Some(gpu) = &self.gpu {
                        gpu.flush()?;
                    }
                    return Err(error);
                }
                self.check_memory(None)?;
                // The recognizer has proved these locals cannot escape or
                // carry values to the next iteration. Drop their VM roots
                // before allocating moments and alternate parameter banks.
                #[cfg(feature = "gpu")]
                if let Some(p) = &compiled {
                    if matches!(instruction,Instruction::Assign{target,..} if target==p.gradient) {
                        let mut frame = env.borrow_mut();
                        for name in &p.release {
                            frame.remove(name);
                        }
                        drop(frame);
                        self.collect_tensors();
                        self.gpu.as_ref().unwrap().compact_tape();
                        continue;
                    }
                }
                if !matches!(
                    instruction,
                    Instruction::TraceLoopStart { .. } | Instruction::TraceLoopEnd { .. }
                ) {
                    self.collect_tensors();
                }
            }
            #[cfg(feature = "gpu")]
            if let Some(plan) = compiled {
                next_segment = None;
                if self.gpu.as_ref().unwrap().compiled() {
                    next_segment = Some(current);
                    let n = plan.count as u64 - 1;
                    visits[current] += n;
                    visits[plan.condition] += n;
                    self.loop_iterations.set(self.loop_iterations.get() + n);
                    self.branch_count.set(self.branch_count.get() + n);
                    let mut values = env.borrow_mut();
                    for name in [plan.step, plan.counter] {
                        if let Some(Value::Int(i)) = values.get(name).cloned() {
                            values.insert(name, Value::Int(i + n as i64));
                        }
                    }
                }
            }
            #[cfg(feature = "gpu")]
            if let Some(gpu) = &self.gpu {
                match &block.terminator {
                    Terminator::Jump { .. } => gpu.checkpoint()?,
                    Terminator::Branch { condition, .. }
                        if crate::gpu::Session::metadata(condition) =>
                    {
                        gpu.checkpoint()?
                    }
                    _ => gpu.flush()?,
                }
            }
            let continuing = self.budget.checkpointing
                && self.pause_at(current, block.instructions.len(), &visits)?;
            if !continuing {
                self.budget.charge()?;
            }
            match &block.terminator {
                Terminator::Jump { target } => {
                    current = successors[0].ok_or_else(|| unknown_block(target))?;
                }
                Terminator::Branch {
                    condition,
                    then,
                    else_target,
                } => {
                    if !continuing {
                        self.branch_count.set(self.branch_count.get() + 1);
                    }
                    let condition_value = self.eval_expr(condition, env, call_depth).await?;
                    let taken = match condition_value {
                        Value::Bool(value) => value,
                        other => {
                            return Err(RuntimeError::new(
                                "IR-EXEC-007",
                                format!("branch condition must be Bool, got {}", other.type_name()),
                            ))
                        }
                    };
                    let (successor, target) = if taken {
                        (successors[0], then)
                    } else {
                        (successors[1], else_target)
                    };
                    current = successor.ok_or_else(|| unknown_block(target))?;
                }
                Terminator::Result { value } => {
                    let value = self.eval_expr(value, env, call_depth).await?;
                    self.finish_trace()?;
                    self.check_memory(Some(&value))?;
                    return Ok(Outcome::Result(value));
                }
                Terminator::Return { value } => {
                    let value = self.eval_expr(value, env, call_depth).await?;
                    self.finish_trace()?;
                    self.check_memory(Some(&value))?;
                    return Ok(Outcome::Return(value));
                }
                Terminator::Trap { code, message } => {
                    if code == "IR-NO-VALUE" {
                        return Ok(Outcome::NoValue);
                    }
                    return Err(RuntimeError::new(code, message.clone()));
                }
                Terminator::Match { subject, arms } => {
                    let _guard = TempRootGuard::new(self);
                    let subject_value = self.eval_expr(subject, env, call_depth).await?;
                    self.push_temporary_root(&subject_value);
                    let mut matched_arm: Option<usize> = None;
                    for (arm_index, arm) in arms.iter().enumerate() {
                        let Some(bindings) = match_pattern(&arm.pattern, &subject_value) else {
                            continue;
                        };
                        let previous: Vec<(String, Option<Value>)> = {
                            let mut env_mut = env.borrow_mut();
                            bindings
                                .into_iter()
                                .map(|(name, value)| {
                                    let old = env_mut.insert(&name, value);
                                    (name, old)
                                })
                                .collect()
                        };
                        let guard_ok = match &arm.guard {
                            None => true,
                            Some(guard_expr) => {
                                if self.budget.checkpointing {
                                    self.shadow_bindings(call_depth, previous.clone());
                                }
                                let guard = self.eval_expr(guard_expr, env, call_depth).await?;
                                if self.budget.checkpointing {
                                    self.shadow_bindings(call_depth, vec![]);
                                }
                                match guard {
                                    Value::Bool(value) => value,
                                    other => {
                                        return Err(RuntimeError::new(
                                            "IR-EXEC-007",
                                            format!(
                                                "match guard must be Bool, got {}",
                                                other.type_name()
                                            ),
                                        ))
                                    }
                                }
                            }
                        };
                        if guard_ok {
                            for (name, old) in &previous {
                                if let Some(value) = env.borrow().get(name) {
                                    self.trace_assign(name, old.as_ref(), value);
                                }
                            }
                            matched_arm = Some(arm_index);
                            break;
                        }
                        let mut env_mut = env.borrow_mut();
                        for (name, old_value) in previous {
                            match old_value {
                                Some(value) => {
                                    env_mut.insert(&name, value);
                                }
                                None => {
                                    env_mut.remove(&name);
                                }
                            }
                        }
                    }
                    let Some(arm_index) = matched_arm else {
                        return Err(RuntimeError::new(
                            "RT-MATCH-001",
                            "no match arm satisfied the value",
                        ));
                    };
                    current = successors[arm_index]
                        .ok_or_else(|| unknown_block(&arms[arm_index].target))?;
                }
            }
        }
    }

    fn collect_tensors(&self) {
        if self.tensors.borrow().is_empty() {
            return;
        }
        let mut roots = std::collections::HashSet::new();
        let mut visited_arrays = std::collections::HashSet::new();
        let mut visited_structs = std::collections::HashSet::new();

        // 1. All bindings in all active frames (including suspended callers)
        for frame in self.active_frames.borrow().iter() {
            let env = frame.borrow();
            for value in env.values() {
                collect_tensor_ids(value, &mut roots, &mut visited_arrays, &mut visited_structs);
            }
        }

        // 2. Retained prior calculation results
        for value in self.active_calculations.borrow().iter() {
            collect_tensor_ids(value, &mut roots, &mut visited_arrays, &mut visited_structs);
        }

        // 3. Temporary roots (in-progress arguments, return handoffs, intermediates)
        for value in self.temporary_roots.borrow().iter() {
            collect_tensor_ids(value, &mut roots, &mut visited_arrays, &mut visited_structs);
        }

        // 4. Bound reason objects and reasoning bindings
        for value in self.reason_objects.borrow().values() {
            collect_tensor_ids(value, &mut roots, &mut visited_arrays, &mut visited_structs);
        }
        for value in self.reasoning_bindings.values() {
            collect_tensor_ids(value, &mut roots, &mut visited_arrays, &mut visited_structs);
        }

        self.tensors.borrow_mut().collect_frame(&mut roots);
    }

    async fn execute_instruction(
        &self,
        instruction: &Instruction,
        env: &Env,
        call_depth: u32,
    ) -> Result<(), RuntimeError> {
        match instruction {
            Instruction::TraceLoopStart {
                loop_id,
                counter,
                counter_slot,
            } => {
                let iteration = match env.borrow().get_slot(counter_slot.get(), counter) {
                    Some(Value::Int(value)) => *value + 1,
                    _ => {
                        return Err(RuntimeError::new(
                            "IR-EXEC-009",
                            "loop trace counter is missing",
                        ))
                    }
                };
                env.borrow_mut()
                    .set_slot(counter_slot.get(), counter, Value::Int(iteration));
                self.loop_iterations.set(self.loop_iterations.get() + 1);
                if !self.trace_suppressed.get() {
                    match self.trace_config.mode {
                        TraceMode::Off => {}
                        TraceMode::Full => {
                            let key = format!("{}:{loop_id}", self.active_frames.borrow().len());
                            self.loop_frames
                                .borrow_mut()
                                .entry(key)
                                .or_default()
                                .push((iteration, trace_env(&env.borrow())));
                        }
                        _ => {
                            if let Some(state) = self
                                .trace_states
                                .borrow_mut()
                                .last_mut()
                                .and_then(Option::as_mut)
                            {
                                state.begin(loop_id, iteration);
                            }
                        }
                    }
                }
                Ok(())
            }
            Instruction::TraceLoopEnd {
                loop_id,
                break_triggered,
                continue_triggered,
            } => {
                if self.trace_config.mode == TraceMode::Off || self.trace_suppressed.get() {
                    return Ok(());
                }
                if self.trace_config.mode == TraceMode::Full {
                    let key = format!("{}:{loop_id}", self.active_frames.borrow().len());
                    let (iteration, previous_state) = self
                        .loop_frames
                        .borrow_mut()
                        .get_mut(&key)
                        .and_then(Vec::pop)
                        .ok_or_else(|| {
                            RuntimeError::new("IR-EXEC-009", "loop trace frame is missing")
                        })?;
                    let event = serde_json::json!({
                        "loop_id": loop_id, "iteration": iteration, "condition": true,
                        "previous_state": previous_state, "updated_state": trace_env(&env.borrow()),
                        "break_triggered": break_triggered, "continue_triggered": continue_triggered,
                    });
                    if self.retain_inline("loop_trace", &event)? {
                        self.loop_trace.borrow_mut().push(event);
                    }
                } else {
                    let id = self.trace_event_id.get() + 1;
                    self.trace_event_id.set(id);
                    let mut states = self.trace_states.borrow_mut();
                    let state = states.last_mut().and_then(Option::as_mut).ok_or_else(|| {
                        RuntimeError::new("TRACE-DELTA-001", "trace state is missing")
                    })?;
                    let first = state.previous_event_id.is_none();
                    let mut event = state.end(loop_id)?;
                    event["event_id"] = serde_json::json!(id);
                    state.previous_event_id = Some(id);
                    event["step_id"] = serde_json::json!(id);
                    event["break_triggered"] = serde_json::json!(break_triggered);
                    event["continue_triggered"] = serde_json::json!(continue_triggered);
                    if first
                        || (self.trace_config.checkpoint_interval > 0
                            && id % self.trace_config.checkpoint_interval == 0)
                    {
                        event["checkpoint"] = state.checkpoint();
                    }
                    drop(states);
                    self.retain_state_event(event)?;
                }
                Ok(())
            }
            Instruction::Assign {
                target,
                expr,
                target_slot,
            } => {
                let value = self.eval_expr(expr, env, call_depth).await?;
                let slot = target_slot.get();
                self.trace_assign(target, env.borrow().get_slot(slot, target), &value);
                env.borrow_mut().set_slot(slot, target, value);
                Ok(())
            }
            Instruction::Expr { expr } => {
                self.eval_expr(expr, env, call_depth).await?;
                Ok(())
            }
            Instruction::IndexAssign {
                collection,
                index,
                expr,
            } => {
                let _guard = TempRootGuard::new(self);
                let collection_value = self.eval_expr(collection, env, call_depth).await?;
                self.push_temporary_root(&collection_value);
                let index_value = self.eval_expr(index, env, call_depth).await?;
                self.push_temporary_root(&index_value);
                let new_value = self.eval_expr(expr, env, call_depth).await?;
                match &collection_value {
                    Value::Array(items) => {
                        let index_int = match index_value {
                            Value::Int(value) => value,
                            _ => {
                                return Err(RuntimeError::new(
                                    "RT-INDEX-001",
                                    "array index must be int",
                                ))
                            }
                        };
                        if index_int < 0 || index_int as usize >= items.borrow().len() {
                            return Err(RuntimeError::new(
                                "RT-INDEX-002",
                                format!("index out of range: {index_int}"),
                            ));
                        }
                        self.trace_mutation(
                            &collection_value,
                            &[index_int.to_string()],
                            Some(&items.borrow()[index_int as usize]),
                            &new_value,
                        );
                        items.borrow_mut()[index_int as usize] = new_value;
                        Ok(())
                    }
                    _ => Err(RuntimeError::new(
                        "RT-INDEX-003",
                        "value is not mutable by index",
                    )),
                }
            }
            Instruction::FieldAssign {
                object,
                member,
                expr,
            } => {
                let _guard = TempRootGuard::new(self);
                let owner = self.eval_expr(object, env, call_depth).await?;
                self.push_temporary_root(&owner);
                let new_value = self.eval_expr(expr, env, call_depth).await?;
                match &owner {
                    Value::Struct(struct_value) => {
                        if !struct_value.fields.borrow().contains_key(member) {
                            return Err(RuntimeError::new(
                                "RT-FIELD-002",
                                "invalid field assignment target",
                            ));
                        }
                        self.trace_mutation(
                            &owner,
                            &["fields".to_owned(), member.clone()],
                            struct_value.fields.borrow().get(member),
                            &new_value,
                        );
                        struct_value
                            .fields
                            .borrow_mut()
                            .insert(member.clone(), new_value);
                        Ok(())
                    }
                    _ => Err(RuntimeError::new(
                        "RT-FIELD-002",
                        "invalid field assignment target",
                    )),
                }
            }
        }
    }

    async fn eval_arguments(
        &self,
        arguments: &[Expr],
        env: &Env,
        call_depth: u32,
    ) -> Result<Vec<Value>, RuntimeError> {
        let mut values = Vec::with_capacity(arguments.len());
        for argument in arguments {
            let value = self.eval_expr(argument, env, call_depth).await?;
            self.push_temporary_root(&value);
            values.push(value);
        }
        self.budget.control.check()?;
        Ok(values)
    }

    async fn eval_expr(
        &self,
        expr: &Expr,
        env: &Env,
        call_depth: u32,
    ) -> Result<Value, RuntimeError> {
        self.budget.control.check()?;
        // During reconstruction, completed operands are returned directly.
        // Open ancestors rebuild their temporary roots in evaluation order.
        let mark = if self.budget.checkpointing {
            let (mark, completed) = self.enter_expression(call_depth);
            if let Some(value) = completed {
                return Ok(value);
            }
            mark
        } else {
            None
        };
        // Leaf expressions need no continuation allocation.
        let result = match expr {
            Expr::Const { kind, value, .. } => const_value(kind, value),
            Expr::Local { name, slot, .. } => env
                .borrow()
                .get_slot(slot.get(), name)
                .cloned()
                .ok_or_else(|| {
                    RuntimeError::new("RT-NAME-001", format!("unknown runtime name: {name}"))
                }),
            _ => Box::pin(self.eval_expr_inner(expr, env, call_depth)).await,
        };
        result
            .and_then(|value| {
                self.budget.control.check()?;
                self.check_memory(Some(&value))?;
                if let Some(mark) = mark {
                    self.complete_expression(call_depth, mark, &value);
                }
                Ok(value)
            })
            .map_err(|error| error.with_source_location(expr.source_span()))
    }

    async fn eval_expr_inner(
        &self,
        expr: &Expr,
        env: &Env,
        call_depth: u32,
    ) -> Result<Value, RuntimeError> {
        match expr {
            Expr::Const { .. } | Expr::Local { .. } => unreachable!("handled by eval_expr"),
            Expr::Array { elements, .. } => {
                let _guard = TempRootGuard::new(self);
                let mut items = Vec::with_capacity(elements.len());
                for element in elements {
                    let val = self.eval_expr(element, env, call_depth).await?;
                    self.push_temporary_root(&val);
                    items.push(val);
                }
                Ok(Value::Array(Rc::new(RefCell::new(items))))
            }
            Expr::Struct {
                type_name, fields, ..
            } => {
                let _guard = TempRootGuard::new(self);
                let mut evaluated = HashMap::new();
                for (name, field_expr) in fields {
                    let val = self.eval_expr(field_expr, env, call_depth).await?;
                    self.push_temporary_root(&val);
                    evaluated.insert(name.clone(), val);
                }
                Ok(Value::Struct(Rc::new(StructValue {
                    type_name: type_name.clone(),
                    fields: RefCell::new(evaluated),
                })))
            }
            Expr::Unary {
                operator, operand, ..
            } => {
                let value = self.eval_expr(operand, env, call_depth).await?;
                match (operator.as_str(), value) {
                    ("Negate", Value::Int(v)) => v.checked_neg().map(Value::Int).ok_or_else(|| {
                        RuntimeError::new(
                            crate::numeric::OVERFLOW,
                            "integer negation overflows the 64-bit Int range",
                        )
                    }),
                    ("Negate", Value::Float(v)) => Ok(Value::Float(-v)),
                    ("Not", Value::Bool(v)) => Ok(Value::Bool(!v)),
                    (op, other) => Err(RuntimeError::new(
                        "RT-TYPE-001",
                        format!("unary {op} is not defined for {}", other.type_name()),
                    )),
                }
            }
            Expr::Binary {
                operator,
                left,
                right,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let left_value = self.eval_expr(left, env, call_depth).await?;
                self.push_temporary_root(&left_value);
                let right_value = self.eval_expr(right, env, call_depth).await?;
                eval_binary(operator, left_value, right_value)
            }
            Expr::Comparison {
                operator,
                left,
                right,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let left_value = self.eval_expr(left, env, call_depth).await?;
                self.push_temporary_root(&left_value);
                let right_value = self.eval_expr(right, env, call_depth).await?;
                eval_comparison(operator, left_value, right_value)
            }
            Expr::Logical {
                operator,
                left,
                right,
                ..
            } => {
                let left_value = as_bool(self.eval_expr(left, env, call_depth).await?)?;
                if operator == "And" {
                    if !left_value {
                        return Ok(Value::Bool(false));
                    }
                } else if left_value {
                    return Ok(Value::Bool(true));
                }
                let right_value = as_bool(self.eval_expr(right, env, call_depth).await?)?;
                Ok(Value::Bool(right_value))
            }
            Expr::Index {
                collection, index, ..
            } => {
                let _guard = TempRootGuard::new(self);
                let collection_value = self.eval_expr(collection, env, call_depth).await?;
                self.push_temporary_root(&collection_value);
                let index_value = self.eval_expr(index, env, call_depth).await?;
                index_value_lookup(collection_value, index_value)
            }
            Expr::Member { object, member, .. } => {
                let owner = self.eval_expr(object, env, call_depth).await?;
                member_lookup(owner, member)
            }
            Expr::CallTensor {
                function_id,
                arguments,
                source_span,
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                #[cfg(feature = "gpu")]
                if let Some(gpu) = &self.gpu {
                    gpu.set_span(source_span.as_ref());
                }
                self.prepare_tensor_budget();
                let result = crate::tensor_dispatch::dispatch(
                    function_id,
                    values.clone(),
                    &self.tensors,
                    #[cfg(feature = "gpu")]
                    self.gpu.as_ref(),
                )
                .map_err(|error| error.with_source_location(source_span.as_ref()))?;
                self.check_memory(Some(&result))?;
                if self.trace_enabled && !self.trace_suppressed.get() {
                    let ordinal = self.next_tensor();
                    let inputs: Vec<_> = values
                        .iter()
                        .map(|value| tensor_trace_value(value, &self.tensors.borrow()))
                        .collect();
                    let event = serde_json::json!({
                        "step_id": format!("step_{ordinal:04}"),
                        "operation_type": "standard_function_call",
                        "function_id": function_id,
                        "inputs": inputs,
                        "output": tensor_trace_value(&result, &self.tensors.borrow()),
                        "status": "success",
                        "diagnostics": [],
                        "operation_id": format!("op_tensor_call_{ordinal:03}"),
                        "semantic_operation": function_id,
                        "lowered_operations": [function_id],
                        "source_ref": source_span,
                    });
                    if self.retain_inline("tensor_trace", &event)? {
                        self.tensor_trace.borrow_mut().push(event);
                    }
                }
                Ok(result)
            }
            Expr::CallVision {
                function_id,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                let (result, trace) = crate::vision_dispatch::call(
                    function_id,
                    &values,
                    &self.resource_root,
                    self.filesystem_read,
                    self.filesystem_write,
                )?;
                if self.retain_inline("vision_trace", &trace)? {
                    self.vision_trace.borrow_mut().push(trace);
                }
                Ok(result)
            }
            Expr::CallRuo {
                function_id,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                let result = crate::ruo_dispatch::call(function_id, values.clone())?;
                for value in &values {
                    if matches!(value, Value::ReasonObject(_) | Value::ReasonTransaction(_)) {
                        self.trace_mutation(value, &[], None, value);
                    }
                    if let Value::ReasonTransaction(transaction) = value {
                        let owner =
                            Value::ReasonObject(transaction.borrow().snapshot.owner.clone());
                        self.trace_mutation(&owner, &[], None, &owner);
                    }
                }
                Ok(result)
            }
            Expr::CallOptimizer {
                function_id,
                arguments,
                source_span,
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                self.prepare_tensor_budget();
                let result = crate::optimizer_dispatch::dispatch(
                    function_id,
                    values,
                    &self.tensors,
                    #[cfg(feature = "gpu")]
                    self.gpu.as_ref(),
                )
                // Optimizer dispatch previously discarded the expression
                // span, making TSF-001 impossible to locate in source.
                .map_err(|error| {
                    RuntimeError::new(
                        &error.code,
                        format!("{} (while executing {function_id})", error.message),
                    )
                    .with_source_location(source_span.as_ref())
                })?;
                self.check_memory(Some(&result))?;
                Ok(result)
            }
            Expr::CallReasoning {
                function_id,
                arguments,
                ..
            } => {
                let expression = arguments
                    .first()
                    .ok_or_else(|| RuntimeError::new("RV-5", "RuntimeCallArgumentCountMismatch"))?;
                let argument = self.eval_expr(expression, env, call_depth).await?;
                let outcome = reasonscript_reasoning_core::execute(
                    function_id,
                    &to_json(&argument),
                    &self.backend,
                )
                .map_err(|error| RuntimeError::new(&error.code, error.message))?;
                if self.retain_inline("reasoning_trace", &outcome.trace)? {
                    self.reasoning_trace.borrow_mut().push(outcome.trace);
                }
                Ok(Value::Json(Rc::new(outcome.value)))
            }
            Expr::CallRelation {
                function_id,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                crate::relation_dispatch::call(function_id, values)
            }
            Expr::RelationFilter {
                source,
                binding,
                binding_slot,
                predicate,
                ..
            } => {
                validate_predicate(predicate)?;
                let _guard = TempRootGuard::new(self);
                let source = self.eval_expr(source, env, call_depth).await?;
                self.push_temporary_root(&source);
                let Value::Array(rows) = source else {
                    return Err(RuntimeError::new(
                        "REL-004",
                        "Relation function requires Array<Struct>",
                    ));
                };
                let scoped = Rc::new(RefCell::new(env.borrow().clone()));
                let row_count = rows.borrow().len();
                let mut kept = Vec::with_capacity(row_count);
                let mut removed = Vec::new();
                let mut accepted_count = 0_u64;
                for index in 0..row_count {
                    let current = rows.borrow()[index].clone();
                    let row = &current;
                    if !matches!(row, Value::Struct(_)) {
                        return Err(RuntimeError::new(
                            "REL-004",
                            "Relation function requires Array<Struct>",
                        ));
                    }
                    let subject = to_json(row);
                    let hypothesis = self.reason_structure.borrow_mut().begin_executable(
                        ExecutableKind::Hypothesis,
                        ReasonUnitSource::Runtime,
                        "CANDIDATE_ADOPTED",
                        subject.clone(),
                        serde_json::json!({"candidate_index": index}),
                    );
                    let hypothesis_ref = self.reason_structure.borrow().executable_ref(&hypothesis);
                    self.reason_structure
                        .borrow_mut()
                        .finish_executable(
                            hypothesis,
                            TerminalStatus::Completed,
                            serde_json::json!({"adopted": true}),
                            Some("CANDIDATE_ADOPTED"),
                            subject.clone(),
                        )
                        .map_err(|code| {
                            RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                        })?;
                    let verification = self.reason_structure.borrow_mut().begin_executable(
                        ExecutableKind::Verification,
                        ReasonUnitSource::Runtime,
                        "CANDIDATE_PREDICATE",
                        subject,
                        serde_json::json!({"candidate_index": index}),
                    );
                    let verification_ref =
                        self.reason_structure.borrow().executable_ref(&verification);
                    if let (Some(hypothesis_ref), Some(verification_ref)) =
                        (hypothesis_ref, verification_ref)
                    {
                        let evidence_ref = self
                            .reason_structure
                            .borrow()
                            .evidence_ref_for_ru(&hypothesis_ref)
                            .ok_or_else(|| {
                                RuntimeError::new(
                                    "CAUSAL-BRIDGE-001",
                                    "candidate Evidence was not recorded",
                                )
                            })?;
                        self.reason_structure
                            .borrow_mut()
                            .record_reason_relation("REQUIRES", &verification_ref, &evidence_ref)
                            .map_err(|code| {
                                RuntimeError::new(code, "invalid native causal relation")
                            })?;
                    } else {
                        self.reason_structure
                            .borrow_mut()
                            .record_reason_relation("REQUIRES", "", "")
                            .map_err(|code| {
                                RuntimeError::new(code, "invalid native causal relation")
                            })?;
                    }
                    scoped
                        .borrow_mut()
                        .set_slot(binding_slot.get(), binding, row.clone());
                    self.relation_rows_scanned
                        .set(self.relation_rows_scanned.get() + 1);
                    // Validated predicates cannot call a function or suspend.
                    if self.budget.checkpointing {
                        self.record_operands(call_depth, false);
                    }
                    let accepted = self.eval_expr(predicate, &scoped, call_depth).await?;
                    if self.budget.checkpointing {
                        self.record_operands(call_depth, true);
                    }
                    match accepted {
                        Value::Bool(true) => {
                            kept.push(row.clone());
                            self.reason_structure
                                .borrow_mut()
                                .finish_executable(
                                    verification,
                                    TerminalStatus::Verified,
                                    serde_json::json!({"accepted": true}),
                                    Some("FACTOR_CONFIRMED"),
                                    to_json(row),
                                )
                                .map_err(|code| {
                                    RuntimeError::new(
                                        code,
                                        "invalid Reason Unit lifecycle transition",
                                    )
                                })?;
                            accepted_count += 1;
                        }
                        Value::Bool(false) => {
                            removed.push(index);
                            self.reason_structure
                                .borrow_mut()
                                .finish_executable(
                                    verification,
                                    TerminalStatus::Rejected,
                                    serde_json::json!({"accepted": false}),
                                    Some("NOT_DIVISIBLE"),
                                    to_json(row),
                                )
                                .map_err(|code| {
                                    RuntimeError::new(
                                        code,
                                        "invalid Reason Unit lifecycle transition",
                                    )
                                })?;
                        }
                        _ => {
                            return Err(RuntimeError::new(
                                "REL-PRED-003",
                                "relation predicate must return Bool",
                            ))
                        }
                    }
                    self.flush_reasoning()?;
                }
                if accepted_count > 0 && self.reason_structure.borrow().reasoning_state_enabled() {
                    let goal = self.reason_structure.borrow_mut().begin_executable(
                        ExecutableKind::GoalEvaluation,
                        ReasonUnitSource::Runtime,
                        "FILTER_GOAL",
                        serde_json::json!({"accepted_count": accepted_count}),
                        serde_json::json!({"source": binding}),
                    );
                    self.reason_structure
                        .borrow_mut()
                        .finish_executable(
                            goal,
                            TerminalStatus::Verified,
                            serde_json::json!({"goal_status": "REACHED"}),
                            Some("GOAL_CONFIRMED"),
                            serde_json::json!({"accepted_count": accepted_count}),
                        )
                        .map_err(|code| {
                            RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                        })?;
                    let termination = self.reason_structure.borrow_mut().begin_executable(
                        ExecutableKind::TerminationCheck,
                        ReasonUnitSource::Runtime,
                        "FILTER_TERMINATION",
                        serde_json::json!({"accepted_count": accepted_count}),
                        serde_json::json!({"source": binding}),
                    );
                    self.reason_structure
                        .borrow_mut()
                        .finish_executable(
                            termination,
                            TerminalStatus::Completed,
                            serde_json::json!({"goal_status": "REACHED"}),
                            None,
                            serde_json::Value::Null,
                        )
                        .map_err(|code| {
                            RuntimeError::new(code, "invalid Reason Unit lifecycle transition")
                        })?;
                    self.flush_reasoning()?;
                }
                if !removed.is_empty() {
                    self.semantic_event("CANDIDATE_PRUNED", serde_json::json!(binding), serde_json::Value::Null,
                        serde_json::json!(removed), serde_json::json!({"before_count": row_count, "after_count": kept.len(), "removed_count": removed.len()}), ReasonUnitSource::Runtime)?;
                }
                Ok(Value::Array(Rc::new(RefCell::new(kept))))
            }
            Expr::ArrayBuilder { .. } => Ok(Value::ArrayBuilder(Rc::new(RefCell::new(
                crate::value::ArrayBuilder {
                    items: Some(Vec::new()),
                },
            )))),
            Expr::CallArrayBuilder {
                builder,
                method,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let owner = self.eval_expr(builder, env, call_depth).await?;
                self.push_temporary_root(&owner);
                let Value::ArrayBuilder(builder) = &owner else {
                    return Err(RuntimeError::new(
                        "COLL-004",
                        "builder method requires an ArrayBuilder",
                    ));
                };
                if builder.borrow().items.is_none() {
                    return Err(RuntimeError::new(
                        "COLL-005",
                        "ArrayBuilder has already been finished",
                    ));
                }
                match (method.as_str(), arguments.as_slice()) {
                    ("append", [item]) => {
                        let value = self.eval_expr(item, env, call_depth).await?.deep_clone();
                        // Evaluating the item can finish an alias of this builder.
                        let length = builder
                            .borrow()
                            .items
                            .as_ref()
                            .ok_or_else(|| {
                                RuntimeError::new(
                                    "COLL-005",
                                    "ArrayBuilder has already been finished",
                                )
                            })?
                            .len()
                            + 1;
                        self.trace_mutation(
                            &owner,
                            &["array_builder".to_owned(), "length".to_owned()],
                            None,
                            &Value::Int(length as i64),
                        );
                        builder.borrow_mut().items.as_mut().unwrap().push(value);
                        self.builder_appends.set(self.builder_appends.get() + 1);
                        Ok(Value::Null)
                    }
                    ("finish", []) => {
                        self.trace_mutation(
                            &owner,
                            &["array_builder".to_owned(), "length".to_owned()],
                            None,
                            &Value::Int(0),
                        );
                        self.trace_mutation(
                            &owner,
                            &["array_builder".to_owned(), "finished".to_owned()],
                            None,
                            &Value::Bool(true),
                        );
                        let items = builder.borrow_mut().items.take().unwrap();
                        Ok(Value::Array(Rc::new(RefCell::new(items))))
                    }
                    _ => Err(RuntimeError::new(
                        "COLL-001",
                        "invalid builder method or argument count",
                    )),
                }
            }
            Expr::CallSemanticEvent {
                function_id,
                arguments,
                ..
            } => {
                if function_id != "reasoning.event" || arguments.len() != 3 {
                    return Err(RuntimeError::new(
                        "REASON-EVENT-001",
                        "reasoning.event expects type, subject, evidence",
                    ));
                }
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                let Value::String(event_type) = &values[0] else {
                    return Err(RuntimeError::new(
                        "REASON-EVENT-001",
                        "event type must be a string",
                    ));
                };
                self.semantic_event(
                    event_type,
                    to_json(&values[1]),
                    to_json(&values[2]),
                    serde_json::json!([]),
                    serde_json::json!({}),
                    ReasonUnitSource::LegacyReasoningEvent,
                )
            }
            Expr::CallArrayAppend {
                collection, item, ..
            } => {
                let _guard = TempRootGuard::new(self);
                let collection_value = self.eval_expr(collection, env, call_depth).await?;
                self.push_temporary_root(&collection_value);
                let item_value = self.eval_expr(item, env, call_depth).await?;
                match collection_value {
                    Value::Array(items) => {
                        let mut new_items = items.borrow().clone();
                        new_items.push(item_value.deep_clone());
                        Ok(Value::Array(Rc::new(RefCell::new(new_items))))
                    }
                    other => Err(RuntimeError::new(
                        "RT-CALL-002",
                        format!(
                            "array.append first argument must be an array, got {}",
                            other.type_name()
                        ),
                    )),
                }
            }
            Expr::CallArrayPrepend {
                collection, item, ..
            } => {
                let _guard = TempRootGuard::new(self);
                let collection_value = self.eval_expr(collection, env, call_depth).await?;
                self.push_temporary_root(&collection_value);
                let item_value = self.eval_expr(item, env, call_depth).await?;
                match collection_value {
                    Value::Array(items) => {
                        let mut new_items = items.borrow().clone();
                        new_items.insert(0, item_value.deep_clone());
                        Ok(Value::Array(Rc::new(RefCell::new(new_items))))
                    }
                    other => Err(RuntimeError::new(
                        "RT-CALL-002",
                        format!(
                            "array.prepend first argument must be an array, got {}",
                            other.type_name()
                        ),
                    )),
                }
            }
            Expr::CallArrayConcat { left, right, .. } => {
                let _guard = TempRootGuard::new(self);
                let left_value = self.eval_expr(left, env, call_depth).await?;
                self.push_temporary_root(&left_value);
                let right_value = self.eval_expr(right, env, call_depth).await?;
                match (left_value, right_value) {
                    (Value::Array(left_items), Value::Array(right_items)) => {
                        let mut new_items = left_items.borrow().clone();
                        new_items.extend(right_items.borrow().iter().cloned());
                        Ok(Value::Array(Rc::new(RefCell::new(new_items))))
                    }
                    (left, right) => Err(RuntimeError::new(
                        "RT-CALL-006",
                        format!(
                            "array.concat arguments must be arrays, got {} and {}",
                            left.type_name(),
                            right.type_name()
                        ),
                    )),
                }
            }
            Expr::CallString {
                function_id,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                crate::string_dispatch::call(function_id, values)
            }
            Expr::CallFoundation {
                function_id,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                let context = crate::foundation_dispatch::FoundationContext {
                    resource_root: &self.resource_root,
                    filesystem_write: self.filesystem_write,
                    max_sequence_elements: self.sequence_limit(),
                    max_artifact_bytes: self.max_artifact_text_bytes,
                };
                let result = crate::foundation_dispatch::call_controlled(
                    function_id,
                    values,
                    &context,
                    &self.budget.control,
                )
                .map_err(|error| match self.budget.memory_limit {
                    Some(limit)
                        if error.code == "SEQ-005"
                            && context.max_sequence_elements < self.max_sequence_elements =>
                    {
                        managed_memory::exceeded(limit)
                    }
                    _ => error,
                })?;
                if function_id == "sequence.range" {
                    self.check_memory(Some(&result))?;
                }
                if self.trace_enabled
                    && !self.trace_suppressed.get()
                    && function_id.starts_with("complex.")
                {
                    let sequence = self.next_complex();
                    let event = serde_json::json!({"sequence": sequence, "operation": function_id,
                        "result": crate::foundation_dispatch::serialize_json(&result)?});
                    if self.retain_inline("complex_trace", &event)? {
                        self.complex_trace.borrow_mut().push(event);
                    }
                }
                Ok(result)
            }
            Expr::CallConsole {
                function_id,
                arguments,
                ..
            } => {
                let _guard = TempRootGuard::new(self);
                let values = self.eval_arguments(arguments, env, call_depth).await?;
                crate::console_dispatch::dispatch(function_id, &values, &self.console_events)
            }
            Expr::CallCast { name, argument, .. } => {
                let value = self.eval_expr(argument, env, call_depth).await?;
                crate::numeric::cast(name, value)
            }
            Expr::CallFunction {
                name, arguments, ..
            } => self.call_function(name, arguments, env, call_depth).await,
            Expr::EnumValue {
                enum_name,
                variant_name,
                ..
            } => Ok(Value::Enum {
                enum_name: Rc::from(enum_name.as_str()),
                variant_name: Rc::from(variant_name.as_str()),
            }),
            Expr::OptionalSome { value, .. } => {
                let inner = self.eval_expr(value, env, call_depth).await?;
                Ok(Value::Optional(Some(Box::new(inner))))
            }
            Expr::OptionalNone { .. } => Ok(Value::Optional(None)),
            Expr::Assert { condition, .. } => match self
                .eval_expr(condition, env, call_depth)
                .await?
            {
                Value::Bool(true) => Ok(Value::Null),
                Value::Bool(false) => Err(RuntimeError::new("TEST-ASSERT-001", "assertion failed")),
                other => Err(RuntimeError::new(
                    "RT-TYPE-001",
                    format!("assert() argument must be Bool, got {}", other.type_name()),
                )),
            },
            Expr::AssertEq {
                actual, expected, ..
            } => {
                let _guard = TempRootGuard::new(self);
                let actual_value = self.eval_expr(actual, env, call_depth).await?;
                self.push_temporary_root(&actual_value);
                let expected_value = self.eval_expr(expected, env, call_depth).await?;
                if actual_value == expected_value {
                    Ok(Value::Null)
                } else {
                    Err(RuntimeError::new(
                        "TEST-ASSERT-001",
                        format!("assertion failed: expected {expected_value}, got {actual_value}"),
                    ))
                }
            }
        }
    }

    async fn call_function(
        &self,
        name: &str,
        argument_exprs: &[Expr],
        env: &Env,
        call_depth: u32,
    ) -> Result<Value, RuntimeError> {
        let &index = self.callable_functions.get(name).ok_or_else(|| {
            RuntimeError::new("RT-CALL-001", format!("unknown runtime function: {name}"))
        })?;
        let prepared = &self.functions[index];
        let function = prepared.function;
        if argument_exprs.len() != function.parameters.len() {
            return Err(RuntimeError::new(
                "RT-CALL-002",
                format!("function argument count mismatch: {name}"),
            ));
        }
        if call_depth >= self.max_call_depth {
            return Err(RuntimeError::new(
                "RT-CALL-003",
                format!("function call depth exceeded: {}", self.max_call_depth),
            ));
        }
        let _args_guard = TempRootGuard::new(self);
        let arguments = self.eval_arguments(argument_exprs, env, call_depth).await?;
        let mut frame = Frame::new(prepared.layout.clone());
        for (name, value) in self
            .reason_objects
            .borrow()
            .iter()
            .chain(&self.reasoning_bindings)
        {
            frame.insert(name, value.clone());
        }
        for ((name, &slot), argument) in function
            .parameters
            .iter()
            .zip(&prepared.parameter_slots)
            .zip(arguments)
        {
            frame.set_slot(slot, name, argument);
        }
        let local_env = Rc::new(RefCell::new(frame));
        self.pending_call.replace(Some((index, local_env)));
        let outcome = poll_fn(|_| match self.returned.take() {
            Some(result) => Poll::Ready(result),
            None => Poll::Pending,
        })
        .await?;
        match outcome {
            Outcome::Return(value) => {
                self.push_temporary_root(&value);
                Ok(value)
            }
            Outcome::NoValue => Err(RuntimeError::new(
                "RT-CALL-004",
                format!("function returned no value: {name}"),
            )),
            Outcome::Result(_) => Err(RuntimeError::new(
                "IR-EXEC-005",
                format!("function {name} used result instead of return"),
            )),
        }
    }
}

/// Counts serialized bytes so trace budgeting measures an event's exact
/// JSON size without materializing a throwaway buffer.
struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn unknown_block(target: &str) -> RuntimeError {
    RuntimeError::new("IR-EXEC-006", format!("unknown block: {target}"))
}

fn trace_env(env: &Frame) -> serde_json::Value {
    let mut visible = std::collections::BTreeMap::new();
    for (name, value) in env.iter() {
        if name.starts_with("__for_") || name.starts_with("__trace_") || name.starts_with("__opt_")
        {
            continue;
        }
        visible.insert(name.to_owned(), to_json(value));
    }
    serde_json::to_value(visible).expect("trace environment is JSON-compatible")
}

fn tensor_trace_value(
    value: &Value,
    store: &reasonscript_tensor_core::TensorStore,
) -> serde_json::Value {
    match value {
        Value::Tensor(id) => store
            .tensor_info(id)
            .unwrap_or_else(|| serde_json::json!({"tensor_id": id.as_ref()})),
        Value::Array(items) => serde_json::Value::Array(
            items
                .borrow()
                .iter()
                .map(|item| tensor_trace_value(item, store))
                .collect(),
        ),
        _ => to_json(value),
    }
}

fn collect_tensor_ids(
    value: &Value,
    roots: &mut std::collections::HashSet<String>,
    visited_arrays: &mut std::collections::HashSet<usize>,
    visited_structs: &mut std::collections::HashSet<usize>,
) {
    match value {
        Value::Tensor(id) => {
            roots.insert(id.to_string());
        }
        Value::Array(items) => {
            let ptr = Rc::as_ptr(items) as usize;
            if visited_arrays.insert(ptr) {
                for item in items.borrow().iter() {
                    collect_tensor_ids(item, roots, visited_arrays, visited_structs);
                }
            }
        }
        Value::ArrayBuilder(builder) => {
            let ptr = Rc::as_ptr(builder) as usize;
            if visited_arrays.insert(ptr) {
                if let Some(items) = &builder.borrow().items {
                    for item in items {
                        collect_tensor_ids(item, roots, visited_arrays, visited_structs);
                    }
                }
            }
        }
        Value::Optional(Some(value)) => {
            collect_tensor_ids(value, roots, visited_arrays, visited_structs);
        }
        Value::Struct(value) => {
            let ptr = Rc::as_ptr(value) as usize;
            if visited_structs.insert(ptr) {
                for item in value.fields.borrow().values() {
                    collect_tensor_ids(item, roots, visited_arrays, visited_structs);
                }
            }
        }
        _ => {}
    }
}

fn validate_predicate(expression: &Expr) -> Result<(), RuntimeError> {
    match expression {
        Expr::Const { .. } | Expr::Local { .. } => Ok(()),
        Expr::Unary { operand, .. } => validate_predicate(operand),
        Expr::Binary { left, right, .. }
        | Expr::Comparison { left, right, .. }
        | Expr::Logical { left, right, .. } => {
            validate_predicate(left)?;
            validate_predicate(right)
        }
        Expr::Member { object, .. } => validate_predicate(object),
        Expr::Index {
            collection, index, ..
        } => {
            validate_predicate(collection)?;
            validate_predicate(index)
        }
        _ => Err(RuntimeError::new(
            "REL-PRED-002",
            "calls and side effects are not allowed in a relation predicate",
        )),
    }
}

fn const_value(kind: &str, value: &serde_json::Value) -> Result<Value, RuntimeError> {
    match kind {
        "int" => value
            .as_i64()
            .map(Value::Int)
            .ok_or_else(|| RuntimeError::new("IR-EXEC-008", "malformed int constant")),
        // An integral float literal may arrive as a JSON integer.
        "float" => value
            .as_f64()
            .filter(|value| value.is_finite())
            .map(Value::Float)
            .ok_or_else(|| RuntimeError::new("IR-EXEC-008", "malformed float constant")),
        "bool" => value
            .as_bool()
            .map(Value::Bool)
            .ok_or_else(|| RuntimeError::new("IR-EXEC-008", "malformed bool constant")),
        "string" => value
            .as_str()
            .map(|text| Value::String(Rc::from(text)))
            .ok_or_else(|| RuntimeError::new("IR-EXEC-008", "malformed string constant")),
        "null" => Ok(Value::Null),
        other => Err(RuntimeError::new(
            "IR-EXEC-008",
            format!("unknown const kind: {other}"),
        )),
    }
}

/// Structurally matches `value` against a `match` terminator arm's
/// `Pattern`. Returns the bindings a successful match would introduce
/// (possibly empty), or `None` if `pattern` does not match `value`.
/// Mirrors `_match_pattern_json` in `frontend/computation_ir/interpreter.py`
/// -- the two must agree on every pattern kind for the Python-vs-Rust
/// parity gate (`test_computation_ir_rust_parity.py`) to hold. Language
/// surface validation already guarantees a `match` statement is
/// exhaustive before this IR is ever produced, so a fully-exhausted arm
/// list (the `RT-MATCH-001` case in the caller) is a defensive fallback,
/// not an expected outcome.
fn match_pattern(pattern: &Pattern, value: &Value) -> Option<Vec<(String, Value)>> {
    match pattern {
        Pattern::Wildcard => Some(Vec::new()),
        Pattern::Binding { name } => Some(vec![(name.clone(), value.clone())]),
        Pattern::Literal {
            value_kind,
            value: literal,
        } => {
            let literal_value = const_value(value_kind, literal).ok()?;
            if &literal_value == value {
                Some(Vec::new())
            } else {
                None
            }
        }
        Pattern::Range {
            lower,
            upper,
            lower_inclusive,
            upper_inclusive,
        } => {
            let subject = match value {
                Value::Int(v) => *v as f64,
                Value::Float(v) => *v,
                _ => return None,
            };
            let lower = lower.as_f64()?;
            let upper = upper.as_f64()?;
            let lower_ok = if *lower_inclusive {
                subject >= lower
            } else {
                subject > lower
            };
            let upper_ok = if *upper_inclusive {
                subject <= upper
            } else {
                subject < upper
            };
            if lower_ok && upper_ok {
                Some(Vec::new())
            } else {
                None
            }
        }
        Pattern::EnumValue {
            enum_name,
            variant_name,
        } => match value {
            Value::Enum {
                enum_name: value_enum,
                variant_name: value_variant,
            } if value_enum.as_ref() == enum_name.as_str()
                && value_variant.as_ref() == variant_name.as_str() =>
            {
                Some(Vec::new())
            }
            _ => None,
        },
        Pattern::OptionalSome { pattern } => match value {
            Value::Optional(Some(inner)) => match_pattern(pattern, inner),
            _ => None,
        },
        Pattern::OptionalNone => match value {
            Value::Optional(None) => Some(Vec::new()),
            _ => None,
        },
        Pattern::Struct { type_name, fields } => match value {
            Value::Struct(struct_value) if &struct_value.type_name == type_name => {
                let mut bindings = Vec::new();
                let struct_fields = struct_value.fields.borrow();
                for (field_name, field_pattern) in fields {
                    let field_value = struct_fields.get(field_name)?;
                    bindings.extend(match_pattern(field_pattern, field_value)?);
                }
                Some(bindings)
            }
            _ => None,
        },
        Pattern::Or { alternatives } => alternatives
            .iter()
            .find_map(|alternative| match_pattern(alternative, value)),
    }
}

fn as_bool(value: Value) -> Result<bool, RuntimeError> {
    match value {
        Value::Bool(value) => Ok(value),
        other => Err(RuntimeError::new(
            "RT-TYPE-001",
            format!("expected Bool, got {}", other.type_name()),
        )),
    }
}

fn eval_binary(operator: &str, left: Value, right: Value) -> Result<Value, RuntimeError> {
    if matches!(operator, "Divide" | "Modulo") {
        let is_zero = match &right {
            Value::Int(0) => true,
            Value::Float(value) => *value == 0.0,
            _ => false,
        };
        if is_zero {
            return Err(RuntimeError::new(
                "RT-ARITH-001",
                "division or modulo by zero",
            ));
        }
    }
    let overflow = || {
        RuntimeError::new(
            crate::numeric::OVERFLOW,
            format!("integer {operator} overflows the 64-bit Int range"),
        )
    };
    match (operator, left, right) {
        ("Add", Value::Int(a), Value::Int(b)) => {
            a.checked_add(b).map(Value::Int).ok_or_else(overflow)
        }
        ("Subtract", Value::Int(a), Value::Int(b)) => {
            a.checked_sub(b).map(Value::Int).ok_or_else(overflow)
        }
        ("Multiply", Value::Int(a), Value::Int(b)) => {
            a.checked_mul(b).map(Value::Int).ok_or_else(overflow)
        }
        // `/` always performs true division (Int / Int -> Float too),
        // matching the L-006 type-checker rule in
        // frontend/language_surface/validation.py.
        ("Divide", Value::Int(a), Value::Int(b)) => {
            crate::numeric::finite(operator, a as f64 / b as f64).map(Value::Float)
        }
        // Python's `%` is floor-modulo (result takes the sign of the
        // divisor), unlike Rust's `%` (truncating remainder, sign of the
        // dividend) -- rem_euclid-with-sign-correction reproduces it.
        ("Modulo", Value::Int(a), Value::Int(b)) => {
            if a == i64::MIN && b == -1 {
                Ok(Value::Int(0))
            } else {
                Ok(Value::Int(python_mod_i64(a, b)))
            }
        }
        // GND-1 numeric promotion: any Float operand promotes an Int
        // operand to Float, so `int OP float` and `float OP int` both
        // evaluate as `float OP float`.
        (op, left, right) => match (
            crate::numeric::as_f64(&left),
            crate::numeric::as_f64(&right),
        ) {
            (Some(a), Some(b)) => {
                let value = match op {
                    "Add" => a + b,
                    "Subtract" => a - b,
                    "Multiply" => a * b,
                    "Divide" => a / b,
                    "Modulo" => python_mod_f64(a, b),
                    other => {
                        return Err(RuntimeError::new(
                            "RT-TYPE-001",
                            format!("unknown arithmetic operator: {other}"),
                        ))
                    }
                };
                crate::numeric::finite(op, value).map(Value::Float)
            }
            _ => Err(RuntimeError::new(
                "RT-TYPE-001",
                format!(
                    "{op} is not defined for {} and {}",
                    left.type_name(),
                    right.type_name()
                ),
            )),
        },
    }
}

fn python_mod_i64(a: i64, b: i64) -> i64 {
    let remainder = a % b;
    if remainder != 0 && (remainder < 0) != (b < 0) {
        remainder + b
    } else {
        remainder
    }
}

fn python_mod_f64(a: f64, b: f64) -> f64 {
    let remainder = a % b;
    if remainder == 0.0 {
        // A zero remainder takes the sign of the divisor, as in Python.
        0.0_f64.copysign(b)
    } else if (remainder < 0.0) != (b < 0.0) {
        remainder + b
    } else {
        remainder
    }
}

pub(crate) fn eval_comparison(
    operator: &str,
    left: Value,
    right: Value,
) -> Result<Value, RuntimeError> {
    let mixed = crate::numeric::compare_mixed(&left, &right);
    if operator == "Equal" {
        return Ok(Value::Bool(match mixed {
            Some(ordering) => ordering.is_eq(),
            None => left == right,
        }));
    }
    if operator == "NotEqual" {
        return Ok(Value::Bool(match mixed {
            Some(ordering) => !ordering.is_eq(),
            None => left != right,
        }));
    }
    let ordering = match (&left, &right) {
        (Value::Int(a), Value::Int(b)) => a.partial_cmp(b),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
        (Value::String(a), Value::String(b)) => a.partial_cmp(b),
        _ if mixed.is_some() => mixed,
        _ => {
            return Err(RuntimeError::new(
                "RT-TYPE-001",
                format!(
                    "{operator} is not defined for {} and {}",
                    left.type_name(),
                    right.type_name()
                ),
            ))
        }
    };
    let ordering = ordering.ok_or_else(|| {
        RuntimeError::new("RT-TYPE-001", format!("{operator} comparison is undefined"))
    })?;
    let result = match operator {
        "GreaterThan" => ordering.is_gt(),
        "GreaterThanOrEqual" => ordering.is_ge(),
        "LessThan" => ordering.is_lt(),
        "LessThanOrEqual" => ordering.is_le(),
        other => {
            return Err(RuntimeError::new(
                "IR-EXEC-009",
                format!("unknown comparison operator: {other}"),
            ))
        }
    };
    Ok(Value::Bool(result))
}

fn index_value_lookup(collection: Value, index: Value) -> Result<Value, RuntimeError> {
    match collection {
        Value::Array(items) => {
            let index_int = match index {
                Value::Int(value) => value,
                _ => return Err(RuntimeError::new("RT-INDEX-001", "array index must be int")),
            };
            let items = items.borrow();
            if index_int < 0 || index_int as usize >= items.len() {
                return Err(RuntimeError::new(
                    "RT-INDEX-002",
                    format!("index out of range: {index_int}"),
                ));
            }
            Ok(items[index_int as usize].clone())
        }
        _ => Err(RuntimeError::new("RT-INDEX-003", "value is not indexable")),
    }
}

fn member_lookup(owner: Value, member: &str) -> Result<Value, RuntimeError> {
    match owner {
        Value::Struct(struct_value) => struct_value
            .fields
            .borrow()
            .get(member)
            .cloned()
            .ok_or_else(|| {
                RuntimeError::new(
                    "RT-FIELD-001",
                    format!("unknown field {member} on {}", struct_value.type_name),
                )
            }),
        Value::Array(items) if member == "length" => Ok(Value::Int(items.borrow().len() as i64)),
        Value::Json(value) => value
            .as_object()
            .and_then(|values| values.get(member))
            .cloned()
            .map(from_json)
            .ok_or_else(|| RuntimeError::new("RT-FIELD-001", format!("unknown field {member}"))),
        other => Err(RuntimeError::new(
            "RT-FIELD-001",
            format!(
                "member access is unsupported: {member} on {}",
                other.type_name()
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::decode;

    #[test]
    fn sampled_tail_and_semantic_events_hold_one_copy() {
        use serde_json::json;
        let program =
            decode(r#"{"schema":"reason-computation-ir/0.2","calculations":[],"functions":[]}"#)
                .unwrap();
        let mut vm = Vm::new(&program);
        vm.configure_trace(
            TraceConfig {
                mode: TraceMode::Sampled,
                ..Default::default()
            },
            true,
        );
        for i in 1..=350 {
            vm.retain_state_event(json!({"event_id": i})).unwrap();
        }
        let retained =
            vm.loop_trace.borrow().len() + vm.sampled_tail.borrow().iter().flatten().count();
        assert_eq!(retained, 201);
        let events = vm.loop_trace();
        assert_eq!(events.len(), retained);
        assert_eq!(
            vm.trace_bytes.get(),
            events.iter().map(managed_memory::encoded).sum::<u64>() as usize
        );
        vm.configure_reason_units(ReasonUnitMode::RusWithState);
        vm.configure_executable_reason_units(ExecutableMode::Full);
        let evidence = json!({"data": "x".repeat(4096)});
        for i in 0..3 {
            vm.semantic_event(
                "HYPOTHESIS_VERIFIED",
                json!(i),
                evidence.clone(),
                json!([]),
                json!({}),
                ReasonUnitSource::LegacyReasoningEvent,
            )
            .unwrap();
        }
        assert_eq!(vm.reason_structure.borrow().pool.values.len(), 1);
        assert!(vm
            .reasoning_trace
            .borrow()
            .iter()
            .all(|e| e["evidence"] == 0));
        vm.configure_reason_units(ReasonUnitMode::Off);
        assert!(vm
            .reasoning_trace()
            .iter()
            .all(|e| e["evidence"] == evidence));
    }

    #[test]
    fn json_member_preserves_unsigned_integer_for_serialization() {
        let object = Value::Json(Rc::new(serde_json::json!({"value": u64::MAX})));
        let member = member_lookup(object, "value").unwrap();
        assert_eq!(
            crate::foundation_dispatch::serialize_json(&member).unwrap(),
            u64::MAX.to_string()
        );
    }

    #[test]
    fn python_mod_matches_python_floor_semantics() {
        // Python: 7 % 3 == 1, -7 % 3 == 2, 7 % -3 == -2, -7 % -3 == -1
        assert_eq!(python_mod_i64(7, 3), 1);
        assert_eq!(python_mod_i64(-7, 3), 2);
        assert_eq!(python_mod_i64(7, -3), -2);
        assert_eq!(python_mod_i64(-7, -3), -1);
    }

    fn run(source: &str) -> Result<Vec<(String, Value)>, RuntimeError> {
        let program = decode(source).expect("valid IR JSON");
        let vm = Vm::new(&program);
        vm.run_calculations(&program)
    }

    // A small fixed native stack must cover even the maximum VM depth.
    fn run_json_on_small_stack(source: &str) -> Result<serde_json::Value, String> {
        const STACK_SIZE: usize = 1024 * 1024;
        let source = source.to_string();
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(move || -> Result<serde_json::Value, String> {
                let results = run(&source).map_err(|error| error.code)?;
                let mut map = serde_json::Map::new();
                for (name, value) in results {
                    map.insert(name, to_json(&value));
                }
                Ok(serde_json::Value::Object(map))
            })
            .expect("failed to spawn test worker thread")
            .join()
            .expect("test worker thread panicked")
    }

    #[test]
    fn integer_division_by_int_is_float() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [{
                    "id": "b1",
                    "instructions": [],
                    "terminator": {
                        "kind": "result",
                        "value": {
                            "op": "binary", "operator": "Divide",
                            "left": {"op": "const", "kind": "int", "value": 7},
                            "right": {"op": "const", "kind": "int", "value": 2}
                        }
                    }
                }]
            }]
        }"#;
        let results = run(ir).expect("no runtime error");
        assert_eq!(results, vec![("Answer".to_string(), Value::Float(3.5))]);
    }

    #[test]
    fn division_by_zero_reports_rt_arith_001() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [{
                    "id": "b1",
                    "instructions": [],
                    "terminator": {
                        "kind": "result",
                        "value": {
                            "op": "binary", "operator": "Divide",
                            "left": {"op": "const", "kind": "int", "value": 1},
                            "right": {"op": "const", "kind": "int", "value": 0}
                        }
                    }
                }]
            }]
        }"#;
        let error = run(ir).expect_err("must fail");
        assert_eq!(error.code, "RT-ARITH-001");
    }

    #[test]
    fn unknown_block_targets_report_ir_exec_006_when_reached() {
        let program = |entry: &str, condition: bool| {
            format!(
                r#"{{
                "schema": "reason-computation-ir/0.1",
                "calculations": ["Answer"],
                "functions": [{{
                    "id": "Answer",
                    "parameters": [],
                    "entry_block": "{entry}",
                    "blocks": [{{
                        "id": "b1",
                        "instructions": [],
                        "terminator": {{
                            "kind": "branch",
                            "condition": {{"op": "const", "kind": "bool", "value": {condition}}},
                            "then": "missing",
                            "else": "b2"
                        }}
                    }}, {{
                        "id": "b2",
                        "instructions": [],
                        "terminator": {{
                            "kind": "result",
                            "value": {{"op": "const", "kind": "int", "value": 1}}
                        }}
                    }}]
                }}]
            }}"#
            )
        };
        // An unknown target is only an error on the path that takes it.
        assert_eq!(
            run(&program("b1", false)).expect("else path is valid"),
            vec![("Answer".to_string(), Value::Int(1))]
        );
        let error = run(&program("b1", true)).expect_err("then path is unknown");
        assert_eq!(error.code, "IR-EXEC-006");
        assert_eq!(error.message, "unknown block: missing");
        let error = run(&program("absent", false)).expect_err("entry is unknown");
        assert_eq!(error.code, "IR-EXEC-006");
        assert_eq!(error.message, "unknown block: absent");
    }

    #[test]
    fn slot_frames_see_injected_results_and_report_unbound_names() {
        let ir = |read: &str| {
            format!(
                r#"{{
                "schema": "reason-computation-ir/0.1",
                "calculations": ["A", "B"],
                "functions": [{{
                    "id": "A",
                    "parameters": [],
                    "entry_block": "a",
                    "blocks": [{{
                        "id": "a",
                        "instructions": [],
                        "terminator": {{"kind": "result", "value": {{"op": "const", "kind": "int", "value": 2}}}}
                    }}]
                }}, {{
                    "id": "B",
                    "parameters": [],
                    "entry_block": "b",
                    "blocks": [{{
                        "id": "b",
                        "instructions": [{{
                            "op": "assign",
                            "target": "y",
                            "expr": {{
                                "op": "binary", "operator": "Multiply",
                                "left": {{"op": "local", "name": "{read}"}},
                                "right": {{"op": "const", "kind": "int", "value": 3}}
                            }}
                        }}],
                        "terminator": {{"kind": "result", "value": {{"op": "local", "name": "y"}}}}
                    }}]
                }}]
            }}"#
            )
        };
        // An earlier calculation's result is injected by name into the
        // later calculation's frame and read through its slot.
        assert_eq!(
            run(&ir("A")).expect("A is bound in B"),
            vec![
                ("A".to_string(), Value::Int(2)),
                ("B".to_string(), Value::Int(6)),
            ]
        );
        let error = run(&ir("missing")).expect_err("name is never bound");
        assert_eq!(error.code, "RT-NAME-001");
        assert_eq!(error.message, "unknown runtime name: missing");
    }

    #[test]
    fn calculation_without_result_contributes_nothing() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [{
                    "id": "b1",
                    "instructions": [{
                        "op": "assign", "target": "x",
                        "expr": {"op": "const", "kind": "int", "value": 1}
                    }],
                    "terminator": {
                        "kind": "trap", "code": "IR-NO-VALUE", "message": "no result"
                    }
                }]
            }]
        }"#;
        let results = run(ir).expect("no runtime error");
        assert!(results.is_empty());
    }

    #[test]
    fn tensor_softmax_executes_in_rust() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [{
                    "id": "b1",
                    "instructions": [],
                    "terminator": {
                        "kind": "result",
                        "value": {
                            "op": "call_tensor", "function_id": "tensor.to_array", "arguments": [{
                                "op": "call_tensor", "function_id": "tensor.softmax", "arguments": [{
                                    "op": "call_tensor", "function_id": "tensor.create", "arguments": [{
                                        "op": "array", "elements": [
                                            {"op": "const", "kind": "float", "value": 1.0},
                                            {"op": "const", "kind": "float", "value": 2.0}
                                        ]
                                    }, {"op": "const", "kind": "string", "value": "f64"}]
                                }]
                            }]
                        }
                    }
                }]
            }]
        }"#;
        let results = run(ir).expect("softmax should execute");
        let values = match &results[0].1 {
            Value::Array(values) => values.borrow(),
            _ => panic!("softmax array"),
        };
        let first = match values[0] {
            Value::Float(value) => value,
            _ => panic!("softmax float"),
        };
        assert!((first - 0.2689414213699951).abs() < 1e-12);
    }

    #[test]
    fn tensor_create_and_to_array_round_trip() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [{
                    "id": "b1",
                    "instructions": [{
                        "op": "assign", "target": "a",
                        "expr": {
                            "op": "call_tensor", "function_id": "tensor.create",
                            "arguments": [
                                {"op": "array", "elements": [
                                    {"op": "const", "kind": "float", "value": 1.0},
                                    {"op": "const", "kind": "float", "value": 2.0}
                                ]},
                                {"op": "const", "kind": "string", "value": "f64"}
                            ]
                        }
                    }],
                    "terminator": {
                        "kind": "result",
                        "value": {
                            "op": "call_tensor", "function_id": "tensor.to_array",
                            "arguments": [{"op": "local", "name": "a"}]
                        }
                    }
                }]
            }]
        }"#;
        let results = run(ir).expect("no runtime error");
        assert_eq!(results.len(), 1);
        match &results[0].1 {
            Value::Array(items) => {
                let items = items.borrow();
                assert_eq!(items.len(), 2);
                assert_eq!(items[0], Value::Float(1.0));
                assert_eq!(items[1], Value::Float(2.0));
            }
            other => panic!("expected an array, got {other:?}"),
        }
    }

    #[test]
    fn array_index_out_of_range_reports_rt_index_002() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [{
                    "id": "b1",
                    "instructions": [],
                    "terminator": {
                        "kind": "result",
                        "value": {
                            "op": "index",
                            "collection": {"op": "array", "elements": [
                                {"op": "const", "kind": "int", "value": 1}
                            ]},
                            "index": {"op": "const", "kind": "int", "value": 5}
                        }
                    }
                }]
            }]
        }"#;
        let error = run(ir).expect_err("must fail");
        assert_eq!(error.code, "RT-INDEX-002");
    }

    #[test]
    fn caller_frame_tensor_survives_callee_collection() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.1",
            "calculations": ["Answer"],
            "functions": [
                {
                    "id": "fn.Callee",
                    "parameters": ["x"],
                    "entry_block": "b1",
                    "blocks": [{
                        "id": "b1",
                        "instructions": [{
                            "op": "assign", "target": "c",
                            "expr": {
                                "op": "call_tensor", "function_id": "tensor.add",
                                "arguments": [
                                    {"op": "local", "name": "x"},
                                    {"op": "const", "kind": "float", "value": 10.0}
                                ]
                            }
                        }],
                        "terminator": {
                            "kind": "return",
                            "value": {"op": "local", "name": "c"}
                        }
                    }]
                },
                {
                    "id": "Answer",
                    "parameters": [],
                    "entry_block": "b1",
                    "blocks": [{
                        "id": "b1",
                        "instructions": [
                            {
                                "op": "assign", "target": "caller_tensor",
                                "expr": {
                                    "op": "call_tensor", "function_id": "tensor.create",
                                    "arguments": [
                                        {"op": "array", "elements": [
                                            {"op": "const", "kind": "float", "value": 5.0}
                                        ]},
                                        {"op": "const", "kind": "string", "value": "f64"}
                                    ]
                                }
                            },
                            {
                                "op": "assign", "target": "callee_res",
                                "expr": {
                                    "op": "call_function", "name": "Callee",
                                    "arguments": [
                                        {"op": "call_tensor", "function_id": "tensor.create",
                                         "arguments": [
                                             {"op": "array", "elements": [
                                                 {"op": "const", "kind": "float", "value": 1.0}
                                             ]},
                                             {"op": "const", "kind": "string", "value": "f64"}
                                         ]}
                                    ]
                                }
                            },
                            {
                                "op": "assign", "target": "final_tensor",
                                "expr": {
                                    "op": "call_tensor", "function_id": "tensor.add",
                                    "arguments": [
                                        {"op": "local", "name": "caller_tensor"},
                                        {"op": "local", "name": "callee_res"}
                                    ]
                                }
                            }
                        ],
                        "terminator": {
                            "kind": "result",
                            "value": {
                                "op": "call_tensor", "function_id": "tensor.to_array",
                                "arguments": [{"op": "local", "name": "final_tensor"}]
                            }
                        }
                    }]
                }
            ]
        }"#;
        let results = run(ir).expect("caller tensor must remain live");
        assert_eq!(results.len(), 1);
        match &results[0].1 {
            Value::Array(items) => {
                let items = items.borrow();
                assert_eq!(items.len(), 1);
                assert_eq!(items[0], Value::Float(16.0));
            }
            other => panic!("expected an array, got {other:?}"),
        }
    }

    #[test]
    fn enum_values_compare_by_name_not_by_string() {
        assert_eq!(
            Value::Enum {
                enum_name: Rc::from("Color"),
                variant_name: Rc::from("Red")
            },
            Value::Enum {
                enum_name: Rc::from("Color"),
                variant_name: Rc::from("Red")
            }
        );
        assert_ne!(
            Value::Enum {
                enum_name: Rc::from("Color"),
                variant_name: Rc::from("Red")
            },
            Value::Enum {
                enum_name: Rc::from("Color"),
                variant_name: Rc::from("Blue")
            }
        );
        assert_ne!(
            Value::Enum {
                enum_name: Rc::from("Color"),
                variant_name: Rc::from("Red")
            },
            Value::String(Rc::from("Red"))
        );
    }

    #[test]
    fn match_dispatches_on_enum_value_falling_through_to_wildcard() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.2",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [
                    {
                        "id": "b1",
                        "instructions": [{
                            "op": "assign", "target": "color",
                            "expr": {"op": "enum_value", "enum_name": "Color", "variant_name": "Green"}
                        }],
                        "terminator": {
                            "kind": "match",
                            "subject": {"op": "local", "name": "color"},
                            "arms": [
                                {
                                    "pattern": {"kind": "enum_value", "enum_name": "Color", "variant_name": "Red"},
                                    "guard": null,
                                    "target": "b_red"
                                },
                                {
                                    "pattern": {"kind": "wildcard"},
                                    "guard": null,
                                    "target": "b_default"
                                }
                            ]
                        }
                    },
                    {
                        "id": "b_red",
                        "instructions": [],
                        "terminator": {"kind": "result", "value": {"op": "const", "kind": "int", "value": 1}}
                    },
                    {
                        "id": "b_default",
                        "instructions": [],
                        "terminator": {"kind": "result", "value": {"op": "const", "kind": "int", "value": 0}}
                    }
                ]
            }]
        }"#;
        let results = run(ir).expect("no runtime error");
        assert_eq!(results, vec![("Answer".to_string(), Value::Int(0))]);
    }

    #[test]
    fn match_binds_optional_some_and_distinguishes_none_from_null() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.2",
            "calculations": ["Some", "None"],
            "functions": [
                {
                    "id": "Some",
                    "parameters": [],
                    "entry_block": "b1",
                    "blocks": [
                        {
                            "id": "b1",
                            "instructions": [{
                                "op": "assign", "target": "value",
                                "expr": {"op": "optional_some", "value": {"op": "const", "kind": "int", "value": 42}}
                            }],
                            "terminator": {
                                "kind": "match",
                                "subject": {"op": "local", "name": "value"},
                                "arms": [
                                    {
                                        "pattern": {"kind": "optional_some", "pattern": {"kind": "binding", "name": "x"}},
                                        "guard": null,
                                        "target": "b_some"
                                    },
                                    {
                                        "pattern": {"kind": "optional_none"},
                                        "guard": null,
                                        "target": "b_none"
                                    }
                                ]
                            }
                        },
                        {
                            "id": "b_some",
                            "instructions": [],
                            "terminator": {"kind": "result", "value": {"op": "local", "name": "x"}}
                        },
                        {
                            "id": "b_none",
                            "instructions": [],
                            "terminator": {"kind": "result", "value": {"op": "const", "kind": "int", "value": -1}}
                        }
                    ]
                },
                {
                    "id": "None",
                    "parameters": [],
                    "entry_block": "b1",
                    "blocks": [
                        {
                            "id": "b1",
                            "instructions": [{
                                "op": "assign", "target": "value",
                                "expr": {"op": "optional_none"}
                            }],
                            "terminator": {
                                "kind": "match",
                                "subject": {"op": "local", "name": "value"},
                                "arms": [
                                    {
                                        "pattern": {"kind": "optional_some", "pattern": {"kind": "binding", "name": "x"}},
                                        "guard": null,
                                        "target": "b_some"
                                    },
                                    {
                                        "pattern": {"kind": "optional_none"},
                                        "guard": null,
                                        "target": "b_none"
                                    }
                                ]
                            }
                        },
                        {
                            "id": "b_some",
                            "instructions": [],
                            "terminator": {"kind": "result", "value": {"op": "local", "name": "x"}}
                        },
                        {
                            "id": "b_none",
                            "instructions": [],
                            "terminator": {"kind": "result", "value": {"op": "const", "kind": "int", "value": -1}}
                        }
                    ]
                }
            ]
        }"#;
        let results = run(ir).expect("no runtime error");
        assert_eq!(
            results,
            vec![
                ("Some".to_string(), Value::Int(42)),
                ("None".to_string(), Value::Int(-1)),
            ]
        );
    }

    #[test]
    fn match_guard_failure_rolls_back_pattern_bindings_before_trying_next_arm() {
        // Both arms bind the subject to `x`; the first arm's guard is
        // false, so its binding must be undone before the second arm's
        // guard runs -- otherwise a stale `x` from the failed first arm
        // could leak into the second arm's guard evaluation.
        let ir = r#"{
            "schema": "reason-computation-ir/0.2",
            "calculations": ["Answer"],
            "functions": [{
                "id": "Answer",
                "parameters": [],
                "entry_block": "b1",
                "blocks": [
                    {
                        "id": "b1",
                        "instructions": [],
                        "terminator": {
                            "kind": "match",
                            "subject": {"op": "const", "kind": "int", "value": 5},
                            "arms": [
                                {
                                    "pattern": {"kind": "binding", "name": "x"},
                                    "guard": {
                                        "op": "comparison", "operator": "GreaterThan",
                                        "left": {"op": "local", "name": "x"},
                                        "right": {"op": "const", "kind": "int", "value": 10}
                                    },
                                    "target": "b_big"
                                },
                                {
                                    "pattern": {"kind": "binding", "name": "x"},
                                    "guard": null,
                                    "target": "b_default"
                                }
                            ]
                        }
                    },
                    {
                        "id": "b_big",
                        "instructions": [],
                        "terminator": {"kind": "result", "value": {"op": "const", "kind": "int", "value": 1}}
                    },
                    {
                        "id": "b_default",
                        "instructions": [],
                        "terminator": {"kind": "result", "value": {"op": "local", "name": "x"}}
                    }
                ]
            }]
        }"#;
        let results = run(ir).expect("no runtime error");
        assert_eq!(results, vec![("Answer".to_string(), Value::Int(5))]);
    }

    #[test]
    fn direct_self_recursion_computes_correctly() {
        // Phase 4 ("制御された再帰"): a function calling itself is no
        // longer rejected at the language-surface level (FN-007 removed)
        // -- this proves the VM's own call-depth machinery (already
        // present for ordinary nested calls) handles a self-referential
        // `call_function` correctly, independent of the Python lowering
        // pipeline.
        let ir = r#"{
            "schema": "reason-computation-ir/0.2",
            "calculations": ["Answer"],
            "functions": [
                {
                    "id": "fn.Factorial",
                    "parameters": ["n"],
                    "entry_block": "b1",
                    "blocks": [
                        {
                            "id": "b1",
                            "instructions": [],
                            "terminator": {
                                "kind": "branch",
                                "condition": {
                                    "op": "comparison", "operator": "LessThanOrEqual",
                                    "left": {"op": "local", "name": "n"},
                                    "right": {"op": "const", "kind": "int", "value": 1}
                                },
                                "then": "b_base",
                                "else": "b_recurse"
                            }
                        },
                        {
                            "id": "b_base",
                            "instructions": [],
                            "terminator": {"kind": "return", "value": {"op": "const", "kind": "int", "value": 1}}
                        },
                        {
                            "id": "b_recurse",
                            "instructions": [],
                            "terminator": {
                                "kind": "return",
                                "value": {
                                    "op": "binary", "operator": "Multiply",
                                    "left": {"op": "local", "name": "n"},
                                    "right": {
                                        "op": "call_function", "name": "Factorial",
                                        "arguments": [{
                                            "op": "binary", "operator": "Subtract",
                                            "left": {"op": "local", "name": "n"},
                                            "right": {"op": "const", "kind": "int", "value": 1}
                                        }]
                                    }
                                }
                            }
                        }
                    ]
                },
                {
                    "id": "Answer",
                    "parameters": [],
                    "entry_block": "b1",
                    "blocks": [{
                        "id": "b1",
                        "instructions": [],
                        "terminator": {
                            "kind": "result",
                            "value": {
                                "op": "call_function", "name": "Factorial",
                                "arguments": [{"op": "const", "kind": "int", "value": 5}]
                            }
                        }
                    }]
                }
            ]
        }"#;
        let result = run_json_on_small_stack(ir).expect("no runtime error");
        assert_eq!(result["Answer"], serde_json::json!(120));
    }

    #[test]
    fn unbounded_recursion_stops_at_max_call_depth_with_rt_call_003() {
        let ir = r#"{
            "schema": "reason-computation-ir/0.2",
            "calculations": ["Answer"],
            "functions": [
                {
                    "id": "fn.Loop",
                    "parameters": ["n"],
                    "entry_block": "b1",
                    "blocks": [{
                        "id": "b1",
                        "instructions": [],
                        "terminator": {
                            "kind": "return",
                            "value": {
                                "op": "call_function", "name": "Loop",
                                "arguments": [{
                                    "op": "binary", "operator": "Add",
                                    "left": {"op": "local", "name": "n"},
                                    "right": {"op": "const", "kind": "int", "value": 1}
                                }]
                            }
                        }
                    }]
                },
                {
                    "id": "Answer",
                    "parameters": [],
                    "entry_block": "b1",
                    "blocks": [{
                        "id": "b1",
                        "instructions": [],
                        "terminator": {
                            "kind": "result",
                            "value": {
                                "op": "call_function", "name": "Loop",
                                "arguments": [{"op": "const", "kind": "int", "value": 0}]
                            }
                        }
                    }]
                }
            ]
        }"#;
        let error_code = run_json_on_small_stack(ir).expect_err("must fail");
        assert_eq!(error_code, "RT-CALL-003");
        // Exercise the scheduler far beyond the public protocol ceiling.
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(move || {
                let program = decode(ir).unwrap();
                let mut vm = Vm::new(&program);
                vm.max_call_depth = 4096;
                let err = vm.run_calculations(&program).unwrap_err();
                assert_eq!(err.code, "RT-CALL-003");
                assert_eq!(vm.budget.peak_frames.get(), 4097);
                assert!(vm.active_frames.borrow().is_empty());
                assert!(vm.temporary_roots.borrow().is_empty());
                assert_eq!(vm.budget.frame_bytes.get(), 0);
                vm.configure_instruction_budget(Some(3));
                assert_eq!(
                    vm.run_calculations(&program).unwrap_err().code,
                    "RT-BUDGET-001"
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn stop_precedence_and_fresh_execution() {
        let program = decode(
            r#"{
            "schema":"reason-computation-ir/0.2", "calculations":["Answer"],
            "functions":[{"id":"Answer","parameters":[],"entry_block":"entry",
              "blocks":[{"id":"entry","instructions":[],"terminator":{"kind":"result",
                "value":{"op":"const","kind":"int","value":42}}}]}]
        }"#,
        )
        .unwrap();
        let mut vm = Vm::new(&program);
        let token = CancellationToken::default();
        vm.configure_execution_control(Some(token.clone()), Some(Duration::ZERO));
        std::thread::spawn(move || token.cancel()).join().unwrap();
        assert_eq!(
            vm.run_calculations(&program).unwrap_err().code,
            "RT-CANCEL-001"
        );
        vm.configure_execution_control(None, Some(Duration::ZERO));
        assert_eq!(
            vm.run_calculations(&program).unwrap_err().code,
            "RT-DEADLINE-001"
        );
        vm.configure_execution_control(None, Some(Duration::from_secs(10)));
        vm.budget
            .control
            .started
            .set(Some(Instant::now() - Duration::from_secs(20)));
        assert_eq!(
            vm.budget.control.check().unwrap_err().code,
            "RT-DEADLINE-001"
        );
        assert_eq!(vm.run_calculations(&program).unwrap()[0].1, Value::Int(42));
    }

    #[test]
    fn deadline_unwinds_suspended_callers_and_trace_state() {
        let program = decode(r#"{
            "schema":"reason-computation-ir/0.2","calculations":["Answer"],
            "functions":[
              {"id":"fn.Spin","parameters":[],"entry_block":"loop",
               "blocks":[{"id":"loop","instructions":[],"terminator":{"kind":"jump","target":"loop"}}]},
              {"id":"Answer","parameters":[],"entry_block":"entry",
               "blocks":[{"id":"entry","instructions":[],"terminator":{"kind":"result",
                 "value":{"op":"binary","operator":"Add","left":{"op":"const","kind":"int","value":1},
                 "right":{"op":"call_function","name":"Spin","arguments":[]}}}}]}]
        }"#).unwrap();
        let mut vm = Vm::new(&program);
        vm.max_loop_iterations = u64::MAX;
        vm.configure_memory_budget(Some(100_000));
        vm.configure_trace(TraceConfig::default(), true);
        vm.configure_execution_control(None, Some(Duration::from_millis(25)));
        assert_eq!(
            vm.run_calculations(&program).unwrap_err().code,
            "RT-DEADLINE-001"
        );
        assert_eq!(vm.budget.peak_frames.get(), 2);
        assert_eq!(vm.budget.frame_bytes.get(), 0);
        assert!(vm.active_frames.borrow().is_empty());
        assert!(vm.temporary_roots.borrow().is_empty());
        assert!(vm.trace_states.borrow().is_empty());
        assert!(vm.pending_call.borrow().is_none());
        assert!(vm.returned.borrow().is_none());
        vm.configure_execution_control(None, None);
        vm.configure_instruction_budget(Some(10));
        assert_eq!(
            vm.run_calculations(&program).unwrap_err().code,
            "RT-BUDGET-001"
        );
    }

    #[test]
    fn stopped_graph_does_not_report_unknown() {
        let token = CancellationToken::default();
        token.cancel();
        let control = ExecutionControl {
            token: Some(token),
            ..Default::default()
        };
        let array = |items| Value::Array(Rc::new(RefCell::new(items)));
        let args = [
            array(vec![]),
            array(vec![]),
            array(vec![Value::Int(1)]),
            Value::Int(1),
            Value::Int(1),
            Value::Int(1),
            Value::Int(1),
        ];
        assert_eq!(
            crate::graph_dispatch::summarize_controlled(&args, &control)
                .unwrap_err()
                .code,
            "RT-CANCEL-001"
        );
    }
}
