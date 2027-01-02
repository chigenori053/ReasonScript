#![forbid(unsafe_code)]
//! In-process runtime request handler. Callers own transport and grant capabilities.
pub use limits::resolve as resolve_limits;
pub use reasonscript_computation_ir::ir::{RUNTIME_ABI, SCHEMA as IR_SCHEMA};
mod limits;
use serde::Deserialize;
use std::env;

use std::io::{self, Write};

use reasonscript_computation_ir::causal::{CausalConfig, CausalMode, CausalObservation};
use reasonscript_computation_ir::causal_bridge::{
    external as external_causal, merge as merge_causal, CausalObservationSource,
};
use reasonscript_computation_ir::reason_structure::{ExecutableMode, ReasonUnitMode};
use reasonscript_computation_ir::reasoning_state::ReasoningStateMode;
use reasonscript_computation_ir::state_causality::StateCausalityMode;
use reasonscript_computation_ir::state_trace::{TraceConfig, TraceMode};
use reasonscript_computation_ir::{
    decode, to_json, CancellationToken, NumericMode, TensorPolicy, Vm,
};

pub const REQUEST_SCHEMA: &str = "reasonscript-runtime-request/1.0";
pub const RESULT_SCHEMA: &str = "reasonscript-runtime-result/1.0";
pub const HOST_PROFILE: &str = "reasonscript-runtime-host/1.0";

pub fn configure_gpu(vm: &mut Vm<'_>) -> Result<(), String> {
    match env::var("REASONSCRIPT_GPU").as_deref() {
        Ok("1") => vm.enable_gpu(),
        Ok("auto") => vm.configure_gpu(true),
        Ok("0") | Err(env::VarError::NotPresent) => Ok(()),
        _ => Err("REASONSCRIPT_GPU must be 0, 1 or auto".into()),
    }
}

/// Preserve streaming serialization of large traces for both CLIs.
pub enum Response {
    Complete(Box<reasonscript_computation_ir::vm::TraceResponse>),
    Checkpoint(serde_json::Value),
    Failure(serde_json::Value),
}

impl Response {
    pub fn ok(&self) -> bool {
        !matches!(self, Self::Failure(_))
    }
}
impl serde::Serialize for Response {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Complete(v) => v.serialize(serializer),
            Self::Checkpoint(v) | Self::Failure(v) => v.serialize(serializer),
        }
    }
}

pub fn run_request(request: &serde_json::Value, token: Option<CancellationToken>) -> Response {
    let request_id = request
        .get("request_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if request["schema"] != REQUEST_SCHEMA {
        return fail_request(request_id, "RTH-PROTO-001", "unsupported request schema");
    }
    if request_id.is_empty() {
        return fail_request(
            request_id,
            "RTH-PROTO-001",
            "runtime request_id must be a non-empty string",
        );
    }
    let operation = if request.pointer("/context/checkpoint").is_some() {
        "execute_checkpoint"
    } else {
        "execute"
    };
    if request.get("operation").and_then(serde_json::Value::as_str) != Some(operation) {
        return fail_request(
            request_id,
            "RTH-PROTO-002",
            "runtime request operation does not match execution context",
        );
    }
    let Some(program_value) = request.get("program") else {
        return fail_request(
            request_id,
            "RTH-PROTO-003",
            "runtime request program is required",
        );
    };
    let Some(context) = request
        .get("context")
        .and_then(serde_json::Value::as_object)
    else {
        return fail_request(
            request_id,
            "RTH-PROTO-003",
            "runtime request context is required",
        );
    };
    if !context
        .get("capabilities")
        .is_some_and(serde_json::Value::is_object)
        || !context
            .get("limits")
            .is_some_and(serde_json::Value::is_object)
        || !context
            .get("trace")
            .is_some_and(serde_json::Value::is_object)
        || !context
            .get("resource_root")
            .is_some_and(serde_json::Value::is_string)
    {
        return fail_request(
            request_id,
            "RTH-PROTO-003",
            "runtime request context is malformed",
        );
    }
    let source = match serde_json::to_string(program_value) {
        Ok(value) => value,
        Err(error) => return fail_request(request_id, "RTH-PROTO-003", &error.to_string()),
    };
    let program = match decode(&source) {
        Ok(program) => program,
        Err(error) => return fail_request(request_id, "IR-DECODE-001", &error.to_string()),
    };
    let numeric_mode_name = request
        .pointer("/context/numeric_mode")
        .and_then(serde_json::Value::as_str);
    if !matches!(numeric_mode_name, Some("compat-reference" | "native-fast")) {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "numeric_mode must be compat-reference or native-fast",
        );
    }
    let numeric_mode = numeric_mode_from_name(numeric_mode_name.unwrap_or("compat-reference"));
    let settings = match RequestLimits::parse(context) {
        Ok(settings) => settings,
        Err(message) => return fail_request(request_id, "RTH-PROTO-004", &message),
    };
    let capabilities = context
        .get("capabilities")
        .and_then(serde_json::Value::as_object)
        .unwrap();
    let filesystem_read = capabilities
        .get("filesystem_read")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let filesystem_write = capabilities
        .get("filesystem_write")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let trace_config = match TraceConfig::from_json(&request["context"]["trace"]) {
        Ok(config) => config,
        Err(error) => return fail_runtime_request(request_id, &error),
    };
    let compact = match context["trace"].get("format") {
        None => false,
        Some(value) if value == "legacy" => false,
        Some(value) if value == "compact" => true,
        _ => {
            return fail_request(
                request_id,
                "RTH-PROTO-004",
                "trace.format must be legacy or compact",
            )
        }
    };
    let trace_enabled = trace_config.mode != TraceMode::Off;
    let transport_tensors = request
        .pointer("/context/transport_tensors")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let resource_root = std::path::PathBuf::from(
        context
            .get("resource_root")
            .and_then(serde_json::Value::as_str)
            .unwrap(),
    );
    let backend = context
        .get("backend")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("RuntimeReal")
        .to_owned();
    let mut vm = Vm::with_runtime_context(
        &program,
        numeric_mode,
        settings.tensor_policy,
        resource_root,
        filesystem_read,
        filesystem_write,
        trace_enabled,
        backend,
        settings.max_call_depth,
        settings.max_loop_iterations,
    );
    if let Err(message) = vm
        .configure_gpu_budget(settings.gpu_bytes, settings.gpu_dispatches)
        .and_then(|_| configure_gpu(&mut vm))
    {
        return fail_request(request_id, "RT-GPU-001", &message);
    }
    vm.configure_execution_control(
        token,
        settings.execution_ms.map(std::time::Duration::from_millis),
    );
    vm.configure_memory_budget(settings.memory);
    vm.configure_instruction_budget(settings.instructions);
    vm.configure_expression_budget(settings.expression_depth, settings.expression_steps);
    vm.configure_foundation_limits(settings.foundation.0, settings.foundation.1);
    let semantic_events = request
        .pointer("/context/reasoning/semantic_events")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let reason_unit_name = request
        .pointer("/context/reason_units")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("off");
    let Some(reason_unit_mode) = ReasonUnitMode::parse(reason_unit_name) else {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "reason_units must be off, ru, rus, or rus_with_state",
        );
    };
    let executable_reason_unit_name = request
        .pointer("/context/executable_reason_units")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("off");
    let Some(executable_reason_unit_mode) = ExecutableMode::parse(executable_reason_unit_name)
    else {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "executable_reason_units must be off, count, or full",
        );
    };
    let state_causality_name = request
        .pointer("/context/state_causality")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("off");
    let Some(state_causality_mode) = StateCausalityMode::parse(state_causality_name) else {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "state_causality must be off, trace, or full",
        );
    };
    if state_causality_mode.enabled() && executable_reason_unit_mode != ExecutableMode::Full {
        return fail_request(
            request_id,
            "STATE-CAUSAL-001",
            "state causality requires executable_reason_units=full",
        );
    }
    let reasoning_state_name = request
        .pointer("/context/reasoning_state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("off");
    let Some(reasoning_state_mode) = ReasoningStateMode::parse(reasoning_state_name) else {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "reasoning_state must be off or lightweight",
        );
    };
    if reasoning_state_mode.enabled() && executable_reason_unit_mode != ExecutableMode::Full {
        return fail_request(
            request_id,
            "RUS-005",
            "reasoning state requires executable_reason_units=full",
        );
    }
    let causal_mode_name = request
        .pointer("/context/causal_evaluation")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("off");
    let Some(causal_mode) = CausalMode::parse(causal_mode_name) else {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "causal_evaluation must be off, dependency, counterfactual, or full",
        );
    };
    let disk = match context["trace"].get("graph") {
        None => false,
        Some(value) if value == "memory" => false,
        Some(value) if value == "disk" => true,
        _ => {
            return fail_request(
                request_id,
                "RTH-PROTO-004",
                "trace.graph must be memory or disk",
            )
        }
    };
    let graph_limit = match context["trace"].get("max_graph_bytes") {
        None => None,
        Some(value) if disk && value.is_u64() => value.as_u64(),
        _ => {
            return fail_request(
                request_id,
                "RTH-PROTO-004",
                "max_graph_bytes requires graph=disk and a nonnegative integer",
            )
        }
    };
    if disk && context["trace"]["scope"] != "all" {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "trace.graph=disk requires scope=all",
        );
    }
    let external_rows = match context.get("causal_observations") {
        None => &[][..],
        Some(serde_json::Value::Array(rows)) => rows.as_slice(),
        _ => {
            return fail_request(
                request_id,
                "CAUSAL-001",
                "causal_observations must be an array",
            )
        }
    };
    let mut causal_observations = Vec::new();
    for row in external_rows {
        match CausalObservation::deserialize(row) {
            Ok(observation) if !disk => causal_observations.push(observation),
            Ok(_) => {}
            Err(error) => return fail_request(request_id, "CAUSAL-001", &error.to_string()),
        }
    }
    let causal_config = CausalConfig {
        mode: causal_mode,
        max_causal_depth: settings.causal_depth,
        max_counterfactual_runs: settings.counterfactual_runs,
    };
    let causal_source_name = request
        .pointer("/context/causal_observation_source")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("external");
    let Some(causal_source) = CausalObservationSource::parse(causal_source_name) else {
        return fail_request(
            request_id,
            "RTH-PROTO-004",
            "causal_observation_source must be external, native, or merge",
        );
    };
    if matches!(
        causal_source,
        CausalObservationSource::Native | CausalObservationSource::Merge
    ) && executable_reason_unit_mode == ExecutableMode::Off
    {
        return fail_request(
            request_id,
            "CAUSAL-BRIDGE-007",
            "native causal observations require executable Reason Units",
        );
    }
    if matches!(
        causal_source,
        CausalObservationSource::Native | CausalObservationSource::Merge
    ) && executable_reason_unit_mode != ExecutableMode::Full
    {
        return fail_request(
            request_id,
            "CAUSAL-BRIDGE-008",
            "native causal observations require executable_reason_units=full",
        );
    }
    let extended = match context["trace"].get("scope") {
        None => false,
        Some(value) if value == "events" => false,
        Some(value) if value == "all" => true,
        _ => {
            return fail_request(
                request_id,
                "RTH-PROTO-004",
                "trace.scope must be events or all",
            )
        }
    };
    let file_limit = match context["trace"].get("max_file_bytes") {
        None => None,
        Some(value) if value.is_u64() => value.as_u64(),
        _ => {
            return fail_request(
                request_id,
                "RTH-PROTO-004",
                "max_file_bytes must be a nonnegative integer",
            )
        }
    };
    vm.configure_trace(trace_config, semantic_events);
    if let Some(output) = context["trace"].get("output") {
        let Some(path) = output.as_str() else {
            return fail_request(request_id, "RTH-PROTO-004", "trace.output must be a path");
        };
        if let Err(error) = vm.start_trace_file(path) {
            return fail_runtime_request(request_id, &error);
        }
    }
    vm.configure_reason_units(reason_unit_mode);
    vm.configure_executable_reason_units(executable_reason_unit_mode);
    // State causality auto-enables the reasoning state, so set this first.
    vm.configure_reasoning_state(reasoning_state_mode);
    vm.configure_state_causality(state_causality_mode);
    if let Some(bytes) = file_limit {
        if let Err(error) = vm.set_trace_file_limit(bytes) {
            return fail_runtime_request(request_id, &error);
        }
    }
    if extended {
        if let Err(error) = vm.stream_reasoning(causal_source, causal_mode) {
            return fail_runtime_request(request_id, &error);
        }
    }
    if disk {
        if let Err(error) = vm.start_disk_graph(graph_limit) {
            drop(vm);
            return fail_runtime_request(request_id, &error);
        }
    }
    #[cfg(all(feature = "gpu", unix))]
    let cpu_start = reasonscript_computation_ir::thread_cpu_ns();
    if let Err(error) = vm.configure_checkpoint(request, &program) {
        drop(vm);
        return fail_runtime_request(request_id, &error);
    }
    let execution_started = Instant::now();
    let execution = match (request.get("entry"), request.get("inputs")) {
        (None, None) => vm.run_calculations(&program),
        (Some(entry), Some(inputs)) if entry.is_string() => vm.run_entry_with_limits(
            &program,
            entry.as_str().unwrap(),
            inputs,
            settings.input_limits,
        ),
        _ => Err(reasonscript_computation_ir::RuntimeError::new(
            "RTH-INPUT-001",
            "entry and inputs must be supplied together",
        )),
    };
    if let Some(checkpoint) = vm.paused_checkpoint() {
        let mut payload = serde_json::json!({
            "schema":RESULT_SCHEMA,"request_id":request_id,"ok":true,"execution_mode":"rust","calculation_results":null,"diagnostics":[],
            "metadata":{"host_profile":HOST_PROFILE,"trace":[],"tensor_metadata":[],"reason_object_metadata":[],"checkpoint":checkpoint}
        });
        if let Some(report) = settings.report {
            payload["metadata"]["effective_limits"] = report;
        }
        if let Some(maximum) = settings.output {
            if serde_json::to_writer(OutputBudget(maximum), &payload).is_err() {
                drop(vm);
                return fail_request(
                    request_id,
                    "RT-BUDGET-002",
                    "checkpoint response exceeds max_output_bytes",
                );
            }
        }
        if let Err(error) = vm.publish_checkpoint() {
            drop(vm);
            return fail_runtime_request(request_id, &error);
        }
        drop(vm);
        return Response::Checkpoint(payload);
    }
    match execution {
        Ok(calculations) => {
            let runtime_execution_ns = execution_started.elapsed().as_nanos() as u64;
            #[cfg(all(feature = "gpu", unix))]
            let cpu_end = reasonscript_computation_ir::thread_cpu_ns();
            let mut causal_bridge = match causal_source {
                CausalObservationSource::External => external_causal(causal_observations),
                CausalObservationSource::Native => vm.take_native_projection(),
                CausalObservationSource::Merge if disk => {
                    let mut bridge = vm.take_native_projection();
                    bridge.source = CausalObservationSource::Merge;
                    bridge
                }
                CausalObservationSource::Merge => {
                    merge_causal(vm.take_native_projection(), &causal_observations)
                }
            };
            let mut state_causality = vm.state_causality_trace();
            let reasoning_state = vm.reasoning_state_trace();
            let full_state = state_causality_mode == StateCausalityMode::Full;
            let evaluation = if disk {
                vm.finish_disk_graph(
                    &mut causal_bridge,
                    external_rows,
                    &causal_config,
                    if full_state {
                        &state_causality.relations
                    } else {
                        &[]
                    },
                    settings.output.is_some(),
                )
            } else {
                vm.evaluate_causal_trace(&causal_bridge, &causal_config, full_state)
            };
            let mut causal_trace = match evaluation {
                Ok(trace) => trace,
                Err(error) => {
                    drop(vm);
                    return fail_runtime_request(request_id, &error);
                }
            };
            if full_state && !disk {
                causal_trace.extend_relations(state_causality.relations.clone());
            }
            causal_trace.metrics.normal_runtime_ns = runtime_execution_ns;
            causal_trace.metrics.counterfactual_cost_ratio = if runtime_execution_ns == 0 {
                None
            } else {
                Some(
                    causal_trace.metrics.counterfactual_runtime_ns as f64
                        / runtime_execution_ns as f64,
                )
            };
            if let Err(error) = vm.write_causal_records(
                &mut causal_bridge,
                &mut causal_trace,
                &mut state_causality,
                settings.output.is_some(),
            ) {
                drop(vm);
                return fail_runtime_request(request_id, &error);
            }
            let tensor_metadata = vm.tensor_metadata();
            let mut results = serde_json::Map::new();
            for (name, value) in calculations {
                results.insert(
                    name,
                    if transport_tensors {
                        vm.transport_value(&value)
                    } else {
                        to_json(&value)
                    },
                );
            }
            let mut runtime_metrics = vm.runtime_metrics();
            #[cfg(all(feature = "gpu", unix))]
            if let Some(gpu) = runtime_metrics
                .get_mut("gpu")
                .filter(|v| v["kernel_ns"].is_object())
            {
                let cpu = cpu_end
                    .zip(cpu_start)
                    .and_then(|(end, start)| end.checked_sub(start));
                let kernels: f64 = gpu["kernel_ns"]
                    .as_object()
                    .unwrap()
                    .values()
                    .filter_map(|a| a.as_array())
                    .flatten()
                    .filter_map(|v| v.as_f64())
                    .sum();
                gpu["profile"] = serde_json::json!({"wall_ns":runtime_execution_ns,"cpu_thread_ns":cpu,"gpu_compute_ns":kernels,"gpu_wait_ns":gpu["wait_ns"]});
            }
            if request
                .pointer("/context/benchmark_metrics")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                runtime_metrics.as_object_mut().unwrap().extend([(
                    "runtime_execution_ns".to_owned(),
                    runtime_execution_ns.into(),
                )]);
            }
            let mut payload = serde_json::json!({
                "schema": RESULT_SCHEMA,
                "request_id": request_id,
                "ok": true,
                "execution_mode": "rust",
                "calculation_results": results,
                "console_output": vm.console_events(),
                "diagnostics": [],
                "metadata": {
                    "host_profile": HOST_PROFILE,
                    "trace": null,
                    "loop_trace": null,
                    "tensor_trace": null,
                    "complex_trace": null,
                    "vision_trace": null,
                    "reasoning_trace": null,
                    "reason_structure_trace": null,
                    "reason_unit_trace": null,
                    "causal_trace": causal_trace,
                    "causal_bridge": causal_bridge,
                    "state_causality": state_causality,
                    "reasoning_state": reasoning_state,
                    "tensor_metadata": tensor_metadata,
                    "console_output": vm.console_events(),
                    "reason_object_metadata": [],
                    "trace_diagnostics": vm.trace_diagnostics(),
                    "runtime_metrics": runtime_metrics,
                },
            });
            if let Some(report) = settings.report {
                payload["metadata"]["effective_limits"] = report;
            }
            let trace_file = match vm.finish_trace_file() {
                Ok(file) => file,
                Err(error) => return fail_runtime_request(request_id, &error),
            };
            if let Some(file) = &trace_file {
                payload["metadata"]["trace_file"] = file.metadata();
            }
            if settings.output.is_some() {
                suppress_timing_metrics(&mut payload["metadata"]);
            }
            let payload = vm.into_trace_response(payload, compact);
            if let Some(maximum) = settings.output {
                if serde_json::to_writer(OutputBudget(maximum), &payload).is_err() {
                    drop(trace_file);
                    return fail_request(
                        request_id,
                        "RT-BUDGET-002",
                        &format!("success response exceeds max_output_bytes ({maximum})"),
                    );
                }
            }
            if let Some(file) = trace_file {
                if let Err(error) = file.publish() {
                    return fail_runtime_request(request_id, &error);
                }
            }
            Response::Complete(Box::new(payload))
        }
        Err(error) => {
            drop(vm);
            fail_runtime_request(request_id, &error)
        }
    }
}

struct RequestLimits {
    report: Option<serde_json::Value>,
    max_call_depth: u32,
    max_loop_iterations: u64,
    instructions: Option<u64>,
    expression_depth: Option<u64>,
    expression_steps: Option<u64>,
    gpu_bytes: Option<u64>,
    gpu_dispatches: Option<u64>,
    memory: Option<u64>,
    execution_ms: Option<u64>,
    output: Option<u64>,
    input_limits: reasonscript_computation_ir::input_abi::InputLimits,
    tensor_policy: TensorPolicy,
    foundation: (usize, usize),
    causal_depth: usize,
    counterfactual_runs: usize,
}

impl RequestLimits {
    fn parse(context: &serde_json::Map<String, serde_json::Value>) -> Result<Self, String> {
        let limits = limits::resolve(&context["limits"])?;
        let get = |name: &str| limits[name].as_u64();
        let required = |name: &str| get(name).expect("required limit has a schema default");
        let count = |name: &str| {
            usize::try_from(required(name)).map_err(|_| format!("{name} exceeds platform capacity"))
        };
        let input_limits = reasonscript_computation_ir::input_abi::InputLimits {
            max_elements: count("max_input_elements")?,
            max_bytes: get("max_input_bytes").map(|n| n as usize),
        };
        let tensor_policy = TensorPolicy {
            max_rank: count("max_rank")?,
            max_elements: count("max_elements")?,
            max_tensor_bytes: count("max_tensor_bytes")?,
            max_live_tensors: count("max_live_tensors")?,
            max_shape_dimension: count("max_shape_dimension")?,
            max_artifact_bytes: count("max_artifact_bytes")?,
            inline_elements: count("inline_elements")?,
            max_autograd_nodes: count("max_autograd_nodes")?,
            max_saved_tensor_bytes: count("max_saved_tensor_bytes")?,
        };
        let foundation = (
            count("max_sequence_elements")?,
            count("max_artifact_text_bytes")?,
        );
        let report = match context.get("report_limits") {
            None | Some(serde_json::Value::Bool(false)) => None,
            Some(serde_json::Value::Bool(true)) => Some(limits.clone()),
            _ => return Err("report_limits must be boolean".into()),
        };
        let causal_depth = size(context, "max_causal_depth", 8)?;
        let counterfactual_runs = size(context, "max_counterfactual_runs", 32)?;
        Ok(Self {
            report,
            max_call_depth: required("max_call_depth") as u32,
            max_loop_iterations: required("max_loop_iterations"),
            instructions: get("max_vm_instructions"),
            expression_depth: get("max_expression_depth"),
            gpu_bytes: get("max_gpu_resident_bytes"),
            gpu_dispatches: get("max_gpu_dispatches"),
            expression_steps: get("max_expression_steps"),
            memory: get("max_managed_bytes"),
            execution_ms: get("max_execution_ms"),
            output: get("max_output_bytes"),
            input_limits,
            tensor_policy,
            foundation,
            causal_depth,
            counterfactual_runs,
        })
    }
}

fn size(
    limits: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    default: usize,
) -> Result<usize, String> {
    match limits.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("{name} must be a nonnegative integer fitting usize")),
    }
}

fn numeric_mode_from_name(name: &str) -> NumericMode {
    match name {
        "native-fast" => NumericMode::NativeFast,
        _ => NumericMode::CompatReference,
    }
}

fn timing_key(key: &str) -> bool {
    ["_ns", "_us", "_ms"].iter().any(|unit| key.ends_with(unit))
}

fn suppress_timing_metrics(metadata: &mut serde_json::Value) {
    // Timing digits must never decide whether the same request fits.
    // Only touch host-owned observations, never user results or events.
    for section in [
        "causal_trace",
        "causal_bridge",
        "state_causality",
        "reasoning_state",
    ] {
        if let Some(metrics) = metadata[section]["metrics"].as_object_mut() {
            for (key, value) in metrics {
                if timing_key(key) {
                    *value = 0.into();
                }
            }
        }
    }
    metadata["causal_trace"]["metrics"]["counterfactual_cost_ratio"] = serde_json::Value::Null;
    if let Some(rows) = metadata["causal_trace"]["counterfactuals"].as_array_mut() {
        for row in rows {
            row["runtime_ns"] = 0.into();
        }
    }
    if let Some(metrics) = metadata["runtime_metrics"].as_object_mut() {
        metrics.remove("runtime_execution_ns");
        if let Some(gpu) = metrics
            .get_mut("gpu")
            .and_then(serde_json::Value::as_object_mut)
        {
            gpu.remove("profile");
            gpu.retain(|key, _| !timing_key(key));
        }
    }
}

// Preflight the exact compact success envelope without allocating a second
// JSON buffer or writing a partial response to a persistent worker stream.
struct OutputBudget(u64);

impl Write for OutputBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("output budget exhausted"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn fail_request(request_id: &str, code: &str, message: &str) -> Response {
    fail_request_with_location(request_id, code, message, None)
}

fn fail_runtime_request(
    request_id: &str,
    error: &reasonscript_computation_ir::RuntimeError,
) -> Response {
    fail_request_with_location(
        request_id,
        &error.code,
        &error.message,
        error.source_location.clone(),
    )
}

fn fail_request_with_location(
    request_id: &str,
    code: &str,
    message: &str,
    source_location: Option<serde_json::Value>,
) -> Response {
    let payload = serde_json::json!({
        "schema": RESULT_SCHEMA,
        "request_id": request_id,
        "ok": false,
        "execution_mode": "rust",
        "calculation_results": null,
        "diagnostics": [{
            "code": code,
            "severity": "error",
            "category": "runtime",
            "message": message,
            "source_location": source_location,
        }],
        "metadata": {
            "host_profile": HOST_PROFILE,
            "trace": [],
            "tensor_metadata": [],
            "reason_object_metadata": [],
        },
    });
    Response::Failure(payload)
}
use std::time::Instant;
