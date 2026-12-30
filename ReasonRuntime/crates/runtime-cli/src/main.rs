#![forbid(unsafe_code)]
//! `reason-runtime-host` -- versioned ReasonScript execution host.
//!
//! Reads a `reasonscript-runtime-request/1.0` envelope (file path argument,
//! or `-` for stdin), executes its computation IR, and returns a
//! `reasonscript-runtime-result/1.0` envelope. Raw
//! `reason-computation-ir/0.1` remains accepted during migration.
//!
//! ```json
//! {"ok": true, "calculation_results": {"Answer": 3.5}}
//! {"ok": false, "error_code": "RT-ARITH-001", "error_message": "..."}
//! ```
//!
//! This shape is deliberately simple JSON (not the full
//! `reasonscript-integrated-runtime/0.1` envelope the Python side emits)
//! so `frontend.computation_ir`'s differential tests can decode it with
//! plain `json.loads` and compare `calculation_results` against the
//! Python IR interpreter's output for the same program.

use serde::Deserialize;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::process::ExitCode;

use reasonscript_computation_ir::causal::{CausalConfig, CausalMode, CausalObservation};
use reasonscript_computation_ir::causal_bridge::{
    external as external_causal, merge as merge_causal, CausalObservationSource,
};
use reasonscript_computation_ir::reason_structure::{ExecutableMode, ReasonUnitMode};
use reasonscript_computation_ir::reasoning_state::ReasoningStateMode;
use reasonscript_computation_ir::state_causality::StateCausalityMode;
use reasonscript_computation_ir::state_trace::{TraceConfig, TraceMode};
use reasonscript_computation_ir::{
    decode, to_json, CancellationToken, NumericMode, TensorPolicy, Vm, DEFAULT_MAX_CALL_DEPTH,
    DEFAULT_MAX_LOOP_ITERATIONS,
};

const REQUEST_SCHEMA: &str = "reasonscript-runtime-request/1.0";
const RESULT_SCHEMA: &str = "reasonscript-runtime-result/1.0";
const HOST_PROFILE: &str = "reasonscript-runtime-host/1.0";

fn main() -> ExitCode {
    // Expression trees and JSON decoding still use the host stack.
    // ReasonScript function depth is handled by the VM's heap stack.
    const STACK_SIZE: usize = 64 * 1024 * 1024;
    std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(run_main)
        .expect("failed to spawn runtime-host worker thread")
        .join()
        .expect("runtime-host worker thread panicked")
}

fn run_main() -> ExitCode {
    let path = env::args().nth(1);
    if path.as_deref() == Some("--serve") {
        use std::io::BufRead;

        // Release training state and the device before thread-local teardown,
        // including EOF, input errors and unwinding.
        #[cfg(feature = "gpu")]
        struct WorkerGuard;
        #[cfg(feature = "gpu")]
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                reasonscript_computation_ir::optimizer_dispatch::release_worker();
            }
        }
        #[cfg(feature = "gpu")]
        let _worker = WorkerGuard;

        // Keep the VM and GPU on their existing thread. A rendezvous
        // channel preserves request order and bounds read-ahead. Only the
        // private input reader signals cancellation; it never writes stdout.
        let (send, receive) = std::sync::mpsc::sync_channel(0);
        let reader = std::thread::Builder::new()
            .name("request-reader".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || -> io::Result<()> {
                let mut active: Option<(String, CancellationToken)> = None;
                for line in io::stdin().lock().lines() {
                    let request =
                        serde_json::from_str::<serde_json::Value>(&line?).unwrap_or_default();
                    let pause = request["schema"] == "reasonscript-runtime-pause/1.0";
                    if pause || request["schema"] == "reasonscript-runtime-cancel/1.0" {
                        if let Some((id, token)) = &active {
                            if request["request_id"].as_str() == Some(id.as_str())
                                && !id.is_empty()
                                && request.as_object().is_some_and(|o| o.len() == 2)
                            {
                                if pause {
                                    token.request_pause()
                                } else {
                                    token.cancel();
                                }
                            }
                        }
                        // One-way control messages never add an extra reply.
                        continue;
                    }
                    let token = CancellationToken::default();
                    active = request["request_id"]
                        .as_str()
                        .map(|id| (id.to_owned(), token.clone()));
                    if send.send((request, token)).is_err() {
                        break;
                    }
                }
                Ok(())
            })
            .expect("failed to spawn request reader");
        for (request, token) in receive {
            if request["schema"] == REQUEST_SCHEMA {
                let status = run_request(&request, Some(token));
                #[cfg(feature = "gpu")]
                reasonscript_computation_ir::optimizer_dispatch::finish_request(
                    status == ExitCode::SUCCESS,
                );
                #[cfg(not(feature = "gpu"))]
                let _ = status;
            } else {
                fail_request("", "RTH-PROTO-001", "expected one runtime request per line");
            }
        }
        return match reader.join() {
            Ok(Ok(())) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        };
    }
    if path.as_deref() == Some("verify-native") {
        println!(
            "{}",
            serde_json::json!({
                "ok": true,
                "profile": HOST_PROFILE,
                "request_schema": REQUEST_SCHEMA,
                "result_schema": RESULT_SCHEMA,
                "runtime_abi": reasonscript_computation_ir::ir::RUNTIME_ABI,
                "input_abi": "reasonscript-input/1.0",
                // Enforced by forbid(unsafe_code) in both crate roots.
                "unsafe_blocks": 0,
                "unsafe_scope": ["runtime-cli", "computation-ir"],
                "gpu_enabled": cfg!(feature = "gpu"),
                "gpu_unsafe_sites": gpu_unsafe_sites(),
            })
        );
        return ExitCode::SUCCESS;
    }
    let source = match read_source(path.as_deref()) {
        Ok(source) => source,
        Err(message) => return fail_io(&message),
    };

    let document: serde_json::Value = match serde_json::from_str(&source) {
        Ok(value) => value,
        Err(error) => return fail("IR-DECODE-001", &error.to_string()),
    };
    if document.get("schema").and_then(serde_json::Value::as_str) == Some(REQUEST_SCHEMA) {
        return run_request(&document, None);
    }

    run_legacy(&source)
}

// First-party GPU exceptions are audited against rustc diagnostics in CI.
fn gpu_unsafe_sites() -> &'static [&'static str] {
    &[
        #[cfg(feature = "gpu")]
        "tensor-gpu/src/lib.rs",
        #[cfg(feature = "gpu")]
        "tensor-gpu/src/simd.rs",
        #[cfg(all(feature = "gpu", unix))]
        "tensor-gpu/src/timing.rs",
    ]
}

fn configure_gpu(vm: &mut Vm<'_>) -> Result<(), String> {
    match env::var("REASONSCRIPT_GPU").as_deref() {
        Ok("1") => vm.enable_gpu(),
        Ok("auto") => vm.configure_gpu(true),
        Ok("0") | Err(env::VarError::NotPresent) => Ok(()),
        _ => Err("REASONSCRIPT_GPU must be 0, 1 or auto".into()),
    }
}

fn run_legacy(source: &str) -> ExitCode {
    let program = match decode(source) {
        Ok(program) => program,
        Err(error) => return fail("IR-DECODE-001", &error.to_string()),
    };

    let mut vm = Vm::with_numeric_mode(&program, numeric_mode_from_env());
    if let Err(message) = configure_gpu(&mut vm) {
        return fail("RT-GPU-001", &message);
    }
    match vm.run_calculations(&program) {
        Ok(calculations) => {
            let mut results = serde_json::Map::new();
            for (name, value) in calculations {
                results.insert(name, to_json(&value));
            }
            let payload = serde_json::json!({
                "ok": true,
                "calculation_results": results,
                "console_output": vm.console_events(),
            });
            emit(&payload);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.code, &error.message),
    }
}

fn run_request(request: &serde_json::Value, token: Option<CancellationToken>) -> ExitCode {
    let request_id = request
        .get("request_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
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
        let payload = serde_json::json!({
            "schema":RESULT_SCHEMA,"request_id":request_id,"ok":true,"execution_mode":"rust","calculation_results":null,"diagnostics":[],
            "metadata":{"host_profile":HOST_PROFILE,"trace":[],"tensor_metadata":[],"reason_object_metadata":[],"checkpoint":checkpoint}
        });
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
        emit(&payload);
        return ExitCode::SUCCESS;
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
            emit(&payload);
            ExitCode::SUCCESS
        }
        Err(error) => {
            drop(vm);
            fail_runtime_request(request_id, &error)
        }
    }
}

/// Writes one JSON envelope line to stdout. Serializing straight into a
/// buffered stdout avoids `Display`'s per-fragment formatter writes, which
/// dominate the cost of large trace payloads; the bytes are identical.
fn emit(payload: &impl serde::Serialize) {
    let mut out = io::BufWriter::with_capacity(1 << 16, io::stdout().lock());
    serde_json::to_writer(&mut out, payload).expect("runtime envelope is serializable");
    out.write_all(b"\n")
        .and_then(|()| out.flush())
        .expect("failed to write runtime envelope to stdout");
}

struct RequestLimits {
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
        let limits = context["limits"]
            .as_object()
            .ok_or("limits must be an object")?;
        use reasonscript_computation_ir::input_abi::*;
        let max_call_depth = positive_limit(limits, "max_call_depth", DEFAULT_MAX_CALL_DEPTH)?
            .unwrap_or(DEFAULT_MAX_CALL_DEPTH);
        let max_loop_iterations = positive_limit(limits, "max_loop_iterations", i64::MAX as u64)?
            .unwrap_or(DEFAULT_MAX_LOOP_ITERATIONS);
        let execution_ms = positive_limit(limits, "max_execution_ms", i64::MAX as u64)?;
        let memory = positive_limit(limits, "max_managed_bytes", i64::MAX as u64)?;
        let instructions = positive_limit(limits, "max_vm_instructions", i64::MAX as u64)?;
        let output = positive_limit(limits, "max_output_bytes", i64::MAX as u64)?;
        let input_limits = InputLimits {
            max_elements: positive_limit(limits, "max_input_elements", MAX_INPUT_ELEMENTS)?
                .unwrap_or(DEFAULT_MAX_INPUT_ELEMENTS),
            max_bytes: positive_limit(limits, "max_input_bytes", MAX_INPUT_BYTES)?,
        };
        let mut tensor_policy = TensorPolicy::default();
        tensor_policy.max_rank = size(limits, "max_rank", tensor_policy.max_rank)?;
        tensor_policy.max_elements = size(limits, "max_elements", tensor_policy.max_elements)?;
        tensor_policy.max_tensor_bytes =
            size(limits, "max_tensor_bytes", tensor_policy.max_tensor_bytes)?;
        tensor_policy.max_live_tensors =
            size(limits, "max_live_tensors", tensor_policy.max_live_tensors)?;
        tensor_policy.max_shape_dimension = size(
            limits,
            "max_shape_dimension",
            tensor_policy.max_shape_dimension,
        )?;
        tensor_policy.max_artifact_bytes = size(
            limits,
            "max_artifact_bytes",
            tensor_policy.max_artifact_bytes,
        )?;
        tensor_policy.inline_elements =
            size(limits, "inline_elements", tensor_policy.inline_elements)?;
        tensor_policy.max_autograd_nodes = size(
            limits,
            "max_autograd_nodes",
            tensor_policy.max_autograd_nodes,
        )?;
        tensor_policy.max_saved_tensor_bytes = size(
            limits,
            "max_saved_tensor_bytes",
            tensor_policy.max_saved_tensor_bytes,
        )?;
        let foundation = (
            size(
                limits,
                "max_sequence_elements",
                reasonscript_computation_ir::foundation_dispatch::DEFAULT_MAX_SEQUENCE_ELEMENTS,
            )?,
            size(
                limits,
                "max_artifact_text_bytes",
                reasonscript_computation_ir::foundation_dispatch::DEFAULT_MAX_ARTIFACT_TEXT_BYTES,
            )?,
        );

        let causal_depth = size(context, "max_causal_depth", 8)?;
        let counterfactual_runs = size(context, "max_counterfactual_runs", 32)?;
        Ok(Self {
            max_call_depth,
            max_loop_iterations,
            instructions,
            expression_depth: positive_limit(limits, "max_expression_depth", i64::MAX as u64)?,
            gpu_bytes: positive_limit(limits, "max_gpu_resident_bytes", 512u64 << 20)?,
            gpu_dispatches: positive_limit(limits, "max_gpu_dispatches", i64::MAX as u64)?,
            expression_steps: positive_limit(limits, "max_expression_steps", i64::MAX as u64)?,
            memory,
            execution_ms,
            output,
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

/// Phase 9: `REASONSCRIPT_NUMERIC_MODE=native-fast` opts into real `f32`
/// rounding and the parallel/rayon op paths (see `NumericMode`'s doc
/// comment). Any other value (including unset) keeps the default,
/// unchanged `CompatReference` behavior.
fn numeric_mode_from_env() -> NumericMode {
    match env::var("REASONSCRIPT_NUMERIC_MODE").as_deref() {
        Ok("native-fast") => NumericMode::NativeFast,
        _ => NumericMode::CompatReference,
    }
}

fn read_source(path: Option<&str>) -> Result<String, String> {
    match path {
        None | Some("-") => {
            let mut buffer = String::new();
            io::stdin()
                .read_to_string(&mut buffer)
                .map_err(|error| error.to_string())?;
            Ok(buffer)
        }
        Some(path) => fs::read_to_string(path).map_err(|error| format!("{path}: {error}")),
    }
}

fn positive_limit<T: TryFrom<u64> + PartialOrd + std::fmt::Display>(
    limits: &serde_json::Map<String, serde_json::Value>,
    name: &str,
    maximum: T,
) -> Result<Option<T>, String> {
    match limits.get(name) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|&n| n > 0)
            .and_then(|n| T::try_from(n).ok())
            .filter(|n| n <= &maximum)
            .map(Some)
            .ok_or_else(|| format!("{name} must be an integer in 1..={maximum}")),
    }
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
                if key.ends_with("_ns") {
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
            gpu.retain(|key, _| !key.ends_with("_ns"));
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

fn fail(code: &str, message: &str) -> ExitCode {
    let payload = serde_json::json!({
        "ok": false,
        "error_code": code,
        "error_message": message,
    });
    emit(&payload);
    ExitCode::FAILURE
}

fn fail_io(message: &str) -> ExitCode {
    fail("IR-IO-001", message)
}

fn fail_request(request_id: &str, code: &str, message: &str) -> ExitCode {
    fail_request_with_location(request_id, code, message, None)
}

fn fail_runtime_request(
    request_id: &str,
    error: &reasonscript_computation_ir::RuntimeError,
) -> ExitCode {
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
) -> ExitCode {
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
    emit(&payload);
    ExitCode::FAILURE
}
use std::time::Instant;
