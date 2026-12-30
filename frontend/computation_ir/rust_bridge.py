"""Bridge to the versioned Rust ``reason-runtime-host`` protocol.

Resolves the source-tree or installed runtime host and runs it
against a `reason-computation-ir/0.1` document, for differentially
testing it against the Python IR interpreter
(`frontend.computation_ir.interpreter`). Mirrors the candidate-path
pattern `toolchain.native_runtime.native_reasonunit_runtime_candidates`
already uses for the (unrelated) native ReasonUnit Runtime binary.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path
from typing import Any

_CRATE_ROOT = Path(__file__).resolve().parents[2] / "ReasonRuntime"
_DISTRIBUTION_ROOT = Path(__file__).resolve().parents[2]


def binary_name() -> str:
    return "reason-runtime-host.exe" if os.name == "nt" else "reason-runtime-host"


def _local_candidates(root: Path, crate: Path, name: str) -> tuple[Path, ...]:
    if os.environ.get("_REASONSCRIPT_TEST_ROOT") == str(root):
        return (crate / "target" / "ci" / "debug" / name,)
    return (
        root / "bin" / name,
        crate / "target" / "release" / name,
        crate / "target" / "debug" / name,
    )


def find_local_binary(root: Path, name: str) -> Path | None:
    """Validate a ReasonRuntime binary without borrowing one from the environment."""
    candidates = _local_candidates(root, root / "ReasonRuntime", name)
    return next((path for path in candidates if path.is_file()), None)


def binary_candidates(*, project_root: Path | None = None) -> tuple[Path, ...]:
    name = binary_name()
    root = _DISTRIBUTION_ROOT
    local = _local_candidates(root, _CRATE_ROOT, name)
    candidates = []
    if configured := os.environ.get("REASONSCRIPT_RUNTIME_HOST"):
        candidates.append(Path(configured))

    # Tests of an installed copy inherit the marker but must use their own host.
    if os.environ.get("_REASONSCRIPT_TEST_ROOT") == str(root):
        return (*candidates, *local)
    if home := os.environ.get("REASONSCRIPT_HOME"):
        candidates.append(Path(home) / "current" / "bin" / name)
    candidates.extend(local)
    if project_root is not None and project_root != root:
        candidates.extend(_local_candidates(project_root, project_root / "ReasonRuntime", name))
    if path_candidate := shutil.which(name):
        candidates.append(Path(path_candidate))
    return tuple(candidates)


def find_binary(*, project_root: Path | None = None) -> Path | None:
    candidates = binary_candidates(project_root=project_root)
    return next((path for path in candidates if path.is_file()), None)


class RustRunResult:
    def __init__(self, ok: bool, calculation_results: dict[str, Any] | None, error_code: str | None, error_message: str | None, metadata: dict[str, Any] | None = None, diagnostic: dict[str, Any] | None = None, console_output: list[dict[str, Any]] | None = None):
        self.ok = ok
        self.calculation_results = calculation_results
        self.error_code = error_code
        self.error_message = error_message
        self.metadata = metadata or {}
        self.diagnostic = diagnostic
        self.console_output = console_output or []


def run_ir(
    ir_document: dict[str, Any],
    *,
    binary: Path | None = None,
    cwd: Path | None = None,
    filesystem_read: bool = True,
    filesystem_write: bool = True,
    backend: str = "RuntimeReal",
    trace_enabled: bool = False,
    trace_config: dict[str, Any] | None = None,
    semantic_events: bool = True,
    reason_units: str = "off",
    executable_reason_units: str = "off",
    benchmark_metrics: bool = False,
    limits: dict[str, int] | None = None,
    entry: str | None = None,
    inputs: dict[str, Any] | None = None,
    worker: Any = None,
) -> RustRunResult:
    resolved = binary or find_binary()
    if resolved is None:
        raise FileNotFoundError(
            "reason-runtime-host binary not found; searched: "
            + ", ".join(str(candidate) for candidate in binary_candidates())
            + ". Build it with: cargo build --manifest-path ReasonRuntime/Cargo.toml"
        )
    request_id = "python-bridge"
    request = {
        "schema": "reasonscript-runtime-request/1.0",
        "request_id": request_id,
        "operation": "execute",
        "program": ir_document,
        "context": {
            "resource_root": str(cwd.resolve()) if cwd is not None else str(Path.cwd().resolve()),
            "capabilities": {
                "filesystem_read": filesystem_read,
                "filesystem_write": filesystem_write,
                "network": False,
            },
            "limits": limits or {},
            "trace": {"enabled": trace_enabled, **(trace_config or {})},
            "reasoning": {"semantic_events": semantic_events},
            "reason_units": reason_units,
            "executable_reason_units": executable_reason_units,
            "benchmark_metrics": benchmark_metrics,
            "numeric_mode": os.environ.get("REASONSCRIPT_NUMERIC_MODE", "compat-reference"),
            "backend": backend,
        },
    }
    if entry is not None or inputs is not None:
        request.update(entry=entry, inputs=inputs)
    if worker is not None:
        payload = worker.exchange(resolved, request, cwd, float(os.environ.get("REASONSCRIPT_RUNTIME_TIMEOUT", "30")))
    else:
        completed = subprocess.run(
            [str(resolved)],
            input=json.dumps(request),
            text=True,
            capture_output=True,
            timeout=float(os.environ.get("REASONSCRIPT_RUNTIME_TIMEOUT", "30")),
            cwd=str(cwd) if cwd is not None else None,
        )
        payload = json.loads(completed.stdout)
    console_output = payload.get("console_output") or payload.get("metadata", {}).get("console_output") or []
    if payload.get("ok"):
        return RustRunResult(
            True, payload["calculation_results"], None, None, payload.get("metadata"), None, console_output
        )
    diagnostics = payload.get("diagnostics", [])
    diagnostic = diagnostics[0] if diagnostics else {}
    return RustRunResult(
        False,
        None,
        diagnostic.get("code", payload.get("error_code")),
        diagnostic.get("message", payload.get("error_message")),
        payload.get("metadata"),
        diagnostic,
        console_output,
    )
