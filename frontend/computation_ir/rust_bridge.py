"""Bridge to the versioned Rust ``reason-runtime-host`` protocol.

Resolves the source-tree or installed runtime host and runs it
against a `reason-computation-ir/0.1` document, for differentially
testing it against the Python IR interpreter
(`frontend.computation_ir.interpreter`). Mirrors the candidate-path
pattern `toolchain.native_runtime.native_reasonunit_runtime_candidates`
already uses for the (unrelated) native ReasonUnit Runtime binary.
"""

from __future__ import annotations

import copy
import json
import re
import os
import shutil
import subprocess
from pathlib import Path
from typing import Any

from toolchain.runtime_platform import native_executable

_CRATE_ROOT = Path(__file__).resolve().parents[2] / "ReasonRuntime"
_DISTRIBUTION_ROOT = Path(__file__).resolve().parents[2]


def binary_name() -> str:
    return native_executable("reason-runtime-host")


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
    checkpoint: dict[str, Any] | None = None,
    trace_config: dict[str, Any] | None = None,
    semantic_events: bool = True,
    reason_units: str = "off",
    executable_reason_units: str = "off",
    causal_observation_source: str | None = None,
    causal_evaluation: str | None = None,
    max_causal_depth: int | None = None,
    max_counterfactual_runs: int | None = None,
    causal_observations: list[dict[str, Any]] | None = None,
    state_causality: str | None = None,
    benchmark_metrics: bool = False,
    report_limits: bool = False,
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
            "limits": {} if limits is None else limits,
            "trace": {"enabled": trace_enabled, **(trace_config or {})},
            "reasoning": {"semantic_events": semantic_events},
            "reason_units": reason_units,
            "executable_reason_units": executable_reason_units,
            "benchmark_metrics": benchmark_metrics,
            "numeric_mode": os.environ.get("REASONSCRIPT_NUMERIC_MODE", "compat-reference"),
            "backend": backend,
        },
    }
    if report_limits:
        request["context"]["report_limits"] = True
    if checkpoint is not None:
        request["operation"] = "execute_checkpoint"
        request["context"]["checkpoint"] = checkpoint
    for name, value in (("causal_observation_source", causal_observation_source),
                        ("causal_evaluation", causal_evaluation),
                        ("max_causal_depth", max_causal_depth),
                        ("max_counterfactual_runs", max_counterfactual_runs),
                        ("causal_observations", causal_observations),
                        ("state_causality", state_causality)):
        if value is not None:
            request["context"][name] = value
    if entry is not None or inputs is not None:
        request.update(entry=entry, inputs=inputs)
    if worker is not None:
        payload = worker.exchange(resolved, request, cwd, float(os.environ.get("REASONSCRIPT_RUNTIME_TIMEOUT", "30")))
    else:
        completed = subprocess.run(
            [str(resolved)],
            input=json.dumps(request),
            encoding="utf-8",
            capture_output=True,
            timeout=float(os.environ.get("REASONSCRIPT_RUNTIME_TIMEOUT", "30")),
            cwd=str(cwd) if cwd is not None else None,
        )
        payload = json.loads(completed.stdout)
    console_output = payload.get("console_output") or payload.get("metadata", {}).get("console_output") or []
    if payload.get("ok"):
        if "checkpoint" in payload["metadata"]:
            return RustRunResult(True, None, None, None, payload["metadata"])
        if trace_config and trace_config.get("scope") == "all":
            info = payload.get("metadata", {}).get("trace_file", {})
            if trace_config.get("graph") == "disk" and info.get("graph", {}).get("storage") != "disk":
                return RustRunResult(False, None, "RTH-TRACE-002", "native host did not confirm disk graph")
            if info.get("schema") != "reasonscript-trace-jsonl/2.0":
                return RustRunResult(False, None, "RTH-TRACE-002",
                                     "native host did not confirm extended trace output")
        if trace_config and "output" in trace_config and "trace_file" not in payload.get("metadata", {}):
            return RustRunResult(False, None, "RTH-TRACE-002",
                                 "native host did not confirm external trace output")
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


def inflate_trace_metadata(metadata: dict[str, Any]) -> dict[str, Any]:
    """Return an independent legacy view of native compact or legacy metadata."""
    from copy import deepcopy

    result = deepcopy(metadata)
    storage = result.pop("trace_storage", None)
    if storage is None:
        return result
    categories = ["loop_trace", "tensor_trace", "vision_trace", "reasoning_trace", "complex_trace"]
    if (storage["schema"] != "reasonscript-trace-storage/1.0"
            or storage["categories"] != categories):
        raise ValueError("unsupported trace storage")

    def resolve(index):
        values = storage["values"]
        if type(index) is not int or not 0 <= index < len(values):
            raise ValueError("invalid trace value index")
        return deepcopy(values[index])

    events = result["reasoning_trace"]
    previous = -1
    for pos in storage["semantic_indices"]:
        if type(pos) is not int or not previous < pos < len(events):
            raise ValueError("invalid semantic event position")
        previous = pos
        events[pos]["evidence"] = resolve(events[pos]["evidence"])
    for section in ("reason_structure_trace", "reason_unit_trace"):
        for row in result[section]["evidence"]:
            row["value"] = resolve(row["value"])
    for unit in result["reason_unit_trace"]["reason_units"]:
        if unit["output"] is not None:
            unit["output"] = resolve(unit["output"])
    result["trace"] = [deepcopy(event) for name in categories for event in result[name]]
    return result


_TRACE_EVENTS = ("loop_trace", "tensor_trace", "vision_trace", "reasoning_trace", "complex_trace")
_REASON_RECORDS = (
    "reason_structure_trace.reason_units", "reason_structure_trace.evidence",
    "reason_structure_trace.execution_states", "reason_structure_trace.execution_bindings",
    "reason_structure_trace.execution_relations", "reason_unit_trace.reason_units",
    "reason_unit_trace.evidence", "reason_unit_trace.relations", "causal_bridge.observations",
    "causal_trace.relations", "causal_trace.counterfactuals", "state_causality.transitions",
    "state_causality.relations",
)


def iter_trace_file(path: Path, descriptor: dict[str, Any]):
    """Yield external events in emission order. Exhaust the iterator to verify integrity."""
    import hashlib

    categories = _TRACE_EVENTS
    if descriptor["schema"] == "reasonscript-trace-jsonl/2.0":
        categories += _REASON_RECORDS
    elif descriptor["schema"] != "reasonscript-trace-jsonl/1.0":
        raise ValueError("unsupported trace file")
    digest = hashlib.sha256()
    count = size = 0
    with path.open("rb") as stream:
        for count, line in enumerate(stream, 1):
            size += len(line)
            digest.update(line)
            record = json.loads(line)
            if (not line.endswith(b"\n") or not isinstance(record, dict)
                    or type(record.get("sequence")) is not int or record["sequence"] != count
                    or record.get("category") not in categories
                    or not isinstance(record.get("event"), dict)):
                raise ValueError(f"invalid trace record at line {count}")
            yield record
    if (count, size, digest.hexdigest()) != (descriptor["events"], descriptor["bytes"], descriptor["sha256"]):
        raise ValueError("trace file integrity mismatch")


def restore_trace_file(path: Path, metadata: dict[str, Any]) -> dict[str, Any]:
    """Materialize a legacy metadata view. Use iter_trace_file for bounded reads."""
    restored = inflate_trace_metadata(metadata)
    info = restored.pop("trace_file")
    for row in iter_trace_file(path, info):
        category = row["category"]
        if category in _TRACE_EVENTS:
            restored[category].append(row["event"])
        else:
            section, field = category.split(".")
            restored[section][field].append(row["event"])
    if info["schema"] == "reasonscript-trace-jsonl/2.0":
        structure = restored["reason_structure_trace"]
        units = structure["reason_units"]
        if structure["mode"] in ("rus", "rus_with_state") and len(units) >= 2:
            structure["reason_structures"] = [{
                "id": "rus:reasoning:structure",
                "unit_refs": [unit["id"] for unit in units],
                "relation_refs": [],
            }]
    restored["trace"] = [event for key in _TRACE_EVENTS for event in restored[key]]
    return restored


def expand_state_checkpoint(event: dict[str, Any], *, max_nodes: int = 1_000_000) -> dict[str, Any]:
    """Return detached visible bindings from a dense or shared state event.

    Each object, array and scalar in the expanded state counts once per
    occurrence. Callers can raise the bound for trusted large snapshots.
    """
    if type(max_nodes) is not int or max_nodes < 1:
        raise ValueError("max_nodes must be a positive integer")
    if not isinstance(event, dict) or ("checkpoint" in event) == ("shared_checkpoint" in event):
        raise ValueError("expected exactly one state checkpoint")
    if "checkpoint" in event:
        bindings, bodies, links = event["checkpoint"], [], []
    else:
        saved = event["shared_checkpoint"]
        if (not isinstance(saved, dict) or set(saved) != {"schema", "bindings", "collections", "links"}
                or saved["schema"] != "reasonscript-state-checkpoint/1.0"):
            raise ValueError("invalid shared checkpoint")
        bindings, bodies, links = saved["bindings"], saved["collections"], saved["links"]
    if (not isinstance(bindings, dict) or not isinstance(bodies, list)
            or not all(isinstance(row, list) for row in bodies) or not isinstance(links, list)):
        raise ValueError("invalid state checkpoint tables")

    edges = {}
    for link in links:
        if not isinstance(link, dict) or set(link) != {"owner", "path", "target"}:
            raise ValueError("invalid checkpoint link")
        owner, path, target = link["owner"], link["path"], link["target"]
        if (type(owner) is not int or type(target) is not int
                or not 0 <= owner <= len(bodies) or not 1 <= target <= len(bodies)
                or not isinstance(path, list) or not path or not all(isinstance(p, str) for p in path)):
            raise ValueError("invalid checkpoint reference")
        key = owner, tuple(path)
        if key in edges:
            raise ValueError("duplicate checkpoint reference")
        edges[key] = target

    remaining = max_nodes
    used = set()
    active = set()

    def visit(value, owner, path, depth):
        nonlocal remaining
        if depth > 256:
            raise ValueError("checkpoint nesting exceeds 256")
        key = owner, path
        if key in edges:
            target = edges[key]
            if value is not None or target in active:
                raise ValueError("invalid or cyclic checkpoint reference")
            used.add(key)
            active.add(target)
            result = visit(bodies[target - 1], target, (), depth)
            active.remove(target)
            return result
        remaining -= 1
        if remaining < 0:
            raise ValueError("checkpoint expansion exceeds max_nodes")
        if isinstance(value, list):
            return [visit(item, owner, path + (str(i),), depth + 1) for i, item in enumerate(value)]
        if isinstance(value, dict):
            return {k: visit(v, owner, path + (k,), depth + 1) for k, v in value.items()}
        return value

    result = visit(bindings, 0, (), 0)
    if len(used) != len(edges) or len(set(edges.values())) != len(bodies):
        raise ValueError("unreachable checkpoint reference or collection")
    return result


def _apply_row_patch(rows, patch):
    """Validate base-relative indices before constructing a detached row table."""
    if (set(patch) != {"patch", "length", "remove", "replace", "append"}
            or type(patch["length"]) is not int or patch["length"] != len(rows) or not rows
            or not all(isinstance(patch[k], list) for k in ("remove", "replace", "append"))
            or len(patch["remove"]) + len(patch["replace"]) > 128):
        raise ValueError("invalid checkpoint row patch")
    removed, replacements = set(), {}
    last = -1
    for index in patch["remove"]:
        if type(index) is not int or not last < index < len(rows):
            raise ValueError("invalid checkpoint deletion")
        removed.add(index)
        last = index
    last = -1
    for item in patch["replace"]:
        if not isinstance(item, list) or len(item) != 2:
            raise ValueError("invalid checkpoint replacement")
        index, value = item
        if type(index) is not int or not last < index < len(rows) or index in removed:
            raise ValueError("invalid checkpoint replacement index")
        replacements[index] = value
        last = index
    result = [replacements.get(i, row) for i, row in enumerate(rows) if i not in removed]
    result.extend(patch["append"])
    return result


def expand_state_changes(event: dict[str, Any], *, max_changes: int = 1_000_000,
                         max_bytes: int = 104_857_600) -> list[dict[str, Any]]:
    """Return detached absolute edits, bounded per event before alias expansion."""
    if any(type(n) is not int or n < 1 for n in (max_changes, max_bytes)):
        raise ValueError("change limits must be positive integers")
    if not isinstance(event, dict) or sum(k in event for k in ("changes", "shared_changes", "compact_changes")) != 1:
        raise ValueError("expected exactly one state change representation")
    shared = "shared_changes" in event
    compact = "compact_changes" in event
    indexed = False
    dictionary = []
    if shared:
        data = event["shared_changes"]
        if (not isinstance(data, dict) or set(data) != {"schema", "groups"}
                or data["schema"] not in ("reasonscript-state-changes/1.0", "reasonscript-state-changes/2.0",
                                          "reasonscript-state-changes/3.0")):
            raise ValueError("invalid shared changes")
        groups = data["groups"]
        compact = data["schema"] == "reasonscript-state-changes/2.0"
        indexed = data["schema"] == "reasonscript-state-changes/3.0"
    elif compact:
        groups = event["compact_changes"]
        if not groups:
            raise ValueError("empty compact changes")
    else:
        groups = event["changes"]
    if not isinstance(groups, list):
        raise ValueError("invalid state changes")

    def pointer(path, relative=False):
        return (isinstance(path, str) and (path.startswith("/") or (relative and not path))
                and not re.search(r"~(?![01])", path))

    def size(value):
        return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode())

    result = []
    total = 2
    previous_paths = None
    for group in groups:
        if compact:
            if not isinstance(group, list) or len(group) not in (2, 4):
                raise ValueError("invalid compact change")
            if len(group) == 2 and shared:
                paths, edits = group
                if paths is not None and not isinstance(paths, list):
                    raise ValueError("invalid compact paths")
                group = {"paths": "previous" if paths is None else paths, "edits": edits}
        grouped = shared and isinstance(group, dict) and set(group) == {"paths", "edits"}
        if grouped:
            paths, edits = group["paths"], group["edits"]
            if indexed and type(paths) is int:
                if not 0 <= paths < len(dictionary):
                    raise ValueError("missing alias path list")
                paths = dictionary[paths]
            elif not indexed and paths == "previous":
                if previous_paths is None:
                    raise ValueError("missing previous alias paths")
                paths = previous_paths
            elif (not isinstance(paths, list) or len(paths) < 2 or not all(map(pointer, paths))
                  or len(set(paths)) != len(paths)):
                raise ValueError("invalid alias paths")
            elif indexed and len(paths) <= 2048 and len(dictionary) < 4:
                dictionary.append(paths)
            previous_paths = paths
            if not isinstance(edits, list) or not edits:
                raise ValueError("invalid alias group")
        else:
            paths, edits = [""], [group]
        count = len(paths) * len(edits)
        if len(result) + count > max_changes:
            raise ValueError("state expansion exceeds max_changes")
        if compact:
            if any(not isinstance(edit, list) or len(edit) != 4 for edit in edits):
                raise ValueError("invalid compact edit")
            edits = [dict(zip(("operation", "path", "old", "new"), edit)) for edit in edits]
        for edit in edits:
            if (not isinstance(edit, dict) or set(edit) != {"operation", "path", "old", "new"}
                    or edit["operation"] not in ("add", "remove", "replace")
                    or not pointer(edit["path"], grouped)):
                raise ValueError("invalid state edit")
        # Prefixes add only their escaped contents to each JSON path.
        total += len(paths) * sum(map(size, edits)) + len(edits) * sum(size(p) - 2 for p in paths)
        total += count - int(not result)
        if total > max_bytes:
            raise ValueError("state expansion exceeds max_bytes")
        for prefix in paths:
            for edit in edits:
                absolute = copy.deepcopy(edit)
                absolute["path"] = prefix + edit["path"]
                result.append(absolute)
    if shared and previous_paths is None:
        raise ValueError("missing alias group")
    if total > max_bytes:
        raise ValueError("state expansion exceeds max_bytes")
    return result


def iter_resolved_state_events(events, *, max_changes=1_000_000, max_change_bytes=104_857_600):
    """Resolve shared edits and incremental snapshots in loop event order.

    Treat the yielded bodies as read-only. Use expand_state_checkpoint
    for detached bindings. Only the last durable table per frame is needed.
    """
    bases = {}
    last_id = 0
    for event in events:
        if not isinstance(event, dict):
            raise ValueError("invalid state event")
        if "shared_changes" in event or "compact_changes" in event:
            field = "shared_changes" if "shared_changes" in event else "compact_changes"
            changes = expand_state_changes(event, max_changes=max_changes, max_bytes=max_change_bytes)
            event = {("changes" if k == field else k):
                     (changes if k == field else v) for k, v in event.items()}
        snapshot = event.get("shared_checkpoint")
        if "shared_checkpoint" not in event or (
            isinstance(snapshot, dict) and snapshot.get("schema") == "reasonscript-state-checkpoint/1.0"
        ):
            yield event
            continue
        fields = {"schema", "bindings", "links", "collections", "durable", "frame_depth"}
        if (not isinstance(snapshot, dict) or "checkpoint" in event
                or set(snapshot) not in (fields, fields | {"base_event_id"})
                or snapshot["schema"] not in ("reasonscript-state-checkpoint/2.0", "reasonscript-state-checkpoint/3.0")
                or not isinstance(snapshot["collections"], list)
                or not isinstance(snapshot["bindings"], dict)
                or not isinstance(snapshot["links"], list)
                or type(snapshot["durable"]) is not bool):
            raise ValueError("invalid incremental snapshot")
        frame, current = event.get("frame_id"), event.get("event_id")
        if type(frame) is not int or frame < 1 or type(current) is not int or current <= last_id:
            raise ValueError("invalid checkpoint order")
        last_id = current
        # A new sibling can replace a callee without a caller event.
        level = snapshot["frame_depth"]
        if type(level) is not int or level < 1:
            raise ValueError("invalid checkpoint frame depth")
        while bases and next(reversed(bases)) > level:
            bases.popitem()
        if level in bases and bases[level][0] != frame:
            del bases[level]
        depth = 0
        prior = []
        if "base_event_id" in snapshot:
            base = snapshot["base_event_id"]
            if type(base) is not int or level not in bases or bases[level][:2] != (frame, base):
                raise ValueError("missing or stale checkpoint base")
            _, _, prior, depth, schema = bases[level]
            if schema != snapshot["schema"]:
                raise ValueError("incompatible checkpoint base")
            depth += 1
            if depth > 31:
                raise ValueError("checkpoint chain too deep")
        bodies = []
        sources = set()
        row_mode = snapshot["schema"] == "reasonscript-state-checkpoint/3.0"
        for body in snapshot["collections"]:
            if isinstance(body, list):
                bodies.append(body)
                continue
            if not isinstance(body, dict):
                raise ValueError("invalid collection reference")
            patch = row_mode and "patch" in body
            source = body.get("patch" if patch else "reuse")
            if (type(source) is not int or not 1 <= source <= len(prior)
                    or (not patch and set(body) != {"reuse"}) or (row_mode and source in sources)):
                raise ValueError("invalid collection reuse")
            sources.add(source)
            rows = prior[source - 1]
            bodies.append(_apply_row_patch(rows, body) if patch else rows)
        if bool(sources) != ("base_event_id" in snapshot):
            raise ValueError("unused checkpoint base")
        if snapshot["durable"]:
            bases[level] = frame, current, bodies, depth, snapshot["schema"]
        yield {**event, "shared_checkpoint": {
            "schema": "reasonscript-state-checkpoint/1.0", "bindings": snapshot["bindings"],
            "links": snapshot["links"], "collections": bodies,
        }}
