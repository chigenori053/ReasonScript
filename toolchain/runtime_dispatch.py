"""Shared Rust-host dispatch for standalone and project execution."""

from __future__ import annotations

import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class RustDispatchError(RuntimeError):
    """A product-visible failure to execute through the native Rust host."""

    reason: str
    code: str
    message: str
    diagnostic: dict[str, Any] | None = None

    def __str__(self) -> str:
        return self.message

    def to_diagnostic(self) -> dict[str, Any]:
        result = dict(self.diagnostic or {})
        result.setdefault("code", self.code)
        result.setdefault("severity", "error")
        result.setdefault("category", "runtime.native")
        result.setdefault("message", self.message)
        result["stage"] = "runtime"
        return result


def execute_rust_program(
    program: Any,
    resource_root: Path,
    filesystem_read: bool,
    filesystem_write: bool,
    *,
    backend: str = "RuntimeReal",
    include_trace: bool = False,
    max_call_depth: int | None = None,
    checkpoint: dict | None = None,
    trace_config: dict[str, Any] | None = None,
    max_loop_iterations: int | None = None,
    max_input_elements: int | None = None,
    max_input_bytes: int | None = None,
    max_execution_ms: int | None = None,
    max_managed_bytes: int | None = None,
    max_vm_instructions: int | None = None,
    max_expression_depth: int | None = None,
    max_expression_steps: int | None = None,
    max_gpu_resident_bytes: int | None = None,
    max_gpu_dispatches: int | None = None,
    max_output_bytes: int | None = None,
) -> dict[str, Any]:
    from frontend.computation_ir import LoweringError
    from frontend.computation_ir.compilation import compile_ir

    try:
        ir_document = compile_ir(program)
    except LoweringError as error:
        raise RustDispatchError(
            "computation_ir_lowering_unsupported",
            "RTH-LOWER-001",
            f"program cannot be lowered to the native computation IR: {error}",
        ) from error
    return execute_rust_ir(
        ir_document,
        resource_root,
        filesystem_read,
        filesystem_write,
        backend=backend,
        include_trace=include_trace,
        max_call_depth=max_call_depth,
        **({"checkpoint": checkpoint} if checkpoint is not None else {}),
        trace_config=trace_config,
        max_loop_iterations=max_loop_iterations,
        max_input_elements=max_input_elements,
        max_input_bytes=max_input_bytes,
        max_execution_ms=max_execution_ms,
        max_managed_bytes=max_managed_bytes,
        max_vm_instructions=max_vm_instructions,
        max_expression_depth=max_expression_depth,
        max_expression_steps=max_expression_steps,
        max_gpu_resident_bytes=max_gpu_resident_bytes,
        max_gpu_dispatches=max_gpu_dispatches,
        max_output_bytes=max_output_bytes,
    )


def execute_rust_ir(
    ir_document: dict[str, Any],
    resource_root: Path,
    filesystem_read: bool,
    filesystem_write: bool,
    *,
    backend: str = "RuntimeReal",
    include_trace: bool = False,
    max_call_depth: int | None = None,
    checkpoint: dict | None = None,
    trace_config: dict[str, Any] | None = None,
    max_loop_iterations: int | None = None,
    max_input_elements: int | None = None,
    max_input_bytes: int | None = None,
    max_execution_ms: int | None = None,
    max_managed_bytes: int | None = None,
    max_vm_instructions: int | None = None,
    max_expression_depth: int | None = None,
    max_expression_steps: int | None = None,
    max_gpu_resident_bytes: int | None = None,
    max_gpu_dispatches: int | None = None,
    max_output_bytes: int | None = None,
    entry: str | None = None,
    inputs: dict[str, Any] | None = None,
    worker: Any = None,
) -> dict[str, Any]:
    from frontend.computation_ir.rust_bridge import find_binary, run_ir

    binary = find_binary()
    if binary is None:
        raise RustDispatchError(
            "rust_binary_missing",
            "RTH-HOST-001",
            "native ReasonScript runtime host is not installed or built",
        )
    unsupported = unsupported_rust_operations(ir_document)
    if unsupported:
        raise RustDispatchError(
            "rust_operation_unsupported",
            "RTH-UNSUPPORTED-001",
            "native runtime does not support: " + ", ".join(unsupported),
        )
    # Trace is observational.  An operation without a trace adapter must not
    # turn an otherwise executable calculation into a runtime failure.
    trace_unsupported = rust_trace_unsupported_operations(ir_document) if include_trace else ()
    if trace_unsupported and trace_config and "output" in trace_config:
        raise RustDispatchError("trace_unsupported", "RTH-TRACE-001",
                                "cannot save a trace for: " + ", ".join(trace_unsupported))
    trace_enabled = include_trace and not trace_unsupported
    # Phase 4 ("制御された再帰"): `None` leaves `max_call_depth` out of the
    # request entirely, so the Rust host falls back to its own
    # DEFAULT_MAX_CALL_DEPTH -- the default value itself isn't duplicated
    # here, only whether the caller (ultimately, `reason.toml`'s
    # `[runtime] max_call_depth` / `max_loop_iterations`) overrides it.
    limits = {
        key: value
        for key, value in (
            ("max_call_depth", max_call_depth),
            ("max_loop_iterations", max_loop_iterations),
            ("max_input_elements", max_input_elements),
            ("max_input_bytes", max_input_bytes),
            ("max_execution_ms", max_execution_ms),
            ("max_managed_bytes", max_managed_bytes),
            ("max_vm_instructions", max_vm_instructions),
            ("max_expression_depth", max_expression_depth),
            ("max_expression_steps", max_expression_steps),
            ("max_gpu_resident_bytes", max_gpu_resident_bytes),
            ("max_gpu_dispatches", max_gpu_dispatches),
            ("max_output_bytes", max_output_bytes),
        )
        if value is not None
    }
    extended = trace_config is not None and trace_config.get("scope") == "all"
    reasoning = dict(reason_units="rus_with_state", executable_reason_units="full",
                     causal_observation_source="native", causal_evaluation="full") if extended else {}
    try:
        outcome = run_ir(
            ir_document,
            binary=binary,
            **({"worker": worker} if worker is not None else {}),
            cwd=resource_root,
            filesystem_read=filesystem_read,
            filesystem_write=filesystem_write,
            backend=backend,
            trace_enabled=trace_enabled,
            **reasoning,
            **({"checkpoint": checkpoint} if checkpoint is not None else {}),
            **({"trace_config": trace_config} if trace_config is not None and not trace_unsupported else {}),
            limits=limits,
            **({"entry": entry, "inputs": inputs} if entry is not None or inputs is not None else {}),
        )
    except subprocess.TimeoutExpired as error:
        raise RustDispatchError(
            "rust_bridge_timeout",
            "RTH-TIMEOUT-001",
            f"native runtime host timed out after {error.timeout:g} seconds; "
            "raise REASONSCRIPT_RUNTIME_TIMEOUT to allow longer runs",
        ) from error
    except (OSError, ValueError) as error:
        raise RustDispatchError(
            "rust_bridge_error",
            "RTH-BRIDGE-001",
            f"native runtime host invocation failed: {error}",
        ) from error
    if not outcome.ok:
        raise RustDispatchError(
            "native_runtime_error",
            outcome.error_code or "RTH-RUNTIME-001",
            outcome.error_message or "native runtime execution failed",
            diagnostic=outcome.diagnostic,
        )
    if "checkpoint" in outcome.metadata:
        return {"schema_version": "reasonscript-integrated-runtime/0.1", "status": "paused",
                "checkpoint": outcome.metadata["checkpoint"]}
    calculations = outcome.calculation_results or {}
    result_value = next(reversed(calculations.values()), None) if calculations else None
    result = {
        "schema_version": "reasonscript-integrated-runtime/0.1",
        "status": "success",
        "result": result_value,
        "calculations": calculations,
        "console_output": getattr(outcome, "console_output", []),
        "tensor_metadata": outcome.metadata.get("tensor_metadata", []),
        "tensor_trace": outcome.metadata.get("tensor_trace", []),
        "loop_trace": outcome.metadata.get("loop_trace", []),
        "vision_trace": outcome.metadata.get("vision_trace", []),
        "reasoning_trace": outcome.metadata.get("reasoning_trace", []),
        "runtime_metrics": outcome.metadata.get("runtime_metrics", {}),
        "trace_diagnostics": outcome.metadata.get("trace_diagnostics", []) + ([{
            "code": "RTH-TRACE-001",
            "severity": "warning",
            "category": "runtime.trace",
            "message": "native runtime trace was omitted for unsupported operations: " + ", ".join(trace_unsupported),
            "operations": list(trace_unsupported),
        }] if trace_unsupported else []),
    }

    if "trace_file" in outcome.metadata:
        result["trace_file"] = outcome.metadata["trace_file"]
    if extended:
        for section in ("reason_structure_trace", "reason_unit_trace", "causal_bridge",
                        "causal_trace", "state_causality", "reasoning_state"):
            result[section] = outcome.metadata[section]
        result.setdefault("complex_trace", [])
    if outcome.metadata.get("complex_trace"):
        result["complex_trace"] = outcome.metadata["complex_trace"]
    return result


def unsupported_rust_operations(ir_document: dict[str, Any]) -> tuple[str, ...]:
    """Preflight namespace calls so unsupported features never masquerade as
    native runtime failures and never need execute-then-fallback probing.
    """
    from toolchain.runtime_manifest import RUST_RUO_FUNCTIONS, RUST_TENSOR_FUNCTIONS

    unsupported: set[str] = set()

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            op = node.get("op")
            function_id = node.get("function_id")
            if op == "call_tensor" and isinstance(function_id, str):
                if function_id.removeprefix("tensor.") not in RUST_TENSOR_FUNCTIONS:
                    unsupported.add(function_id)
            elif op == "call_ruo" and isinstance(function_id, str):
                if function_id not in RUST_RUO_FUNCTIONS:
                    unsupported.add(function_id)
            for value in node.values():
                walk(value)
        elif isinstance(node, list):
            for item in node:
                walk(item)

    walk(ir_document)
    return tuple(sorted(unsupported))


def rust_trace_unsupported_operations(ir_document: dict[str, Any]) -> tuple[str, ...]:
    unsupported: set[str] = set()

    def walk(node: Any) -> None:
        if isinstance(node, dict):
            if node.get("op") == "call_optimizer":
                unsupported.add(str(node.get("function_id", node.get("op"))))
            for value in node.values():
                walk(value)
        elif isinstance(node, list):
            for item in node:
                walk(item)

    walk(ir_document)
    return tuple(sorted(unsupported))
