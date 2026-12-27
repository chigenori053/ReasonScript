"""Distribution completeness contracts shared by installation and diagnostics."""
from __future__ import annotations

import hashlib
import importlib
import json
import os
import re
import subprocess
import sys
import tempfile
import unicodedata
from pathlib import Path
from typing import Any

VISION_DISTRIBUTION_PROFILE = "reasonscript-vision-install-distribution/0.1"

DISTRIBUTION_TARGETS = (
    "toolchain", "scripts", "schemas", "frontend", "runtime", "examples",
    "standard_library", "metadata", "playground", "conformance", "canonical_fixtures",
    "VisualizationRuntime", "ReasonRuntime", "ClusterRuntime",
)

COMPONENTS = (
    ("cli", "reason"),
    ("runtime-core", "runtime"),
    ("toolchain", "toolchain"),
    ("scripts", "scripts"),
    ("frontend-core", "frontend"),
    ("schemas", "schemas"),
    ("standard-library", "standard_library"),
    ("examples", "examples"),
    ("metadata", "metadata"),
    ("playground-backend", "playground/backend"),
    ("conformance-core", "conformance"),
    ("canonical-fixtures", "canonical_fixtures"),
    ("ml-evaluation-visualization-v0.2", "runtime/visualization/evaluation"),
    ("vision-runtime-v0.1", "ReasonRuntime/crates/vision-core"),
    ("geometry-runtime-v0.1", "ReasonRuntime/crates/geometry-core"),
    ("semantic-visualization-runtime-v0.1", "VisualizationRuntime"),
    ("reasonunit-runtime-v1.0", "ReasonRuntime/crates/reason-object-core"),
    ("runtime-host-v1.0", "ReasonRuntime"),
    ("cluster-runtime-v0.2", "ClusterRuntime"),
)

EVALUATION_IMPORTS = (
    "runtime", "runtime.data", "runtime.visualization", "runtime.visualization.evaluation",
    "runtime.visualization.evaluation.model", "runtime.visualization.evaluation.metrics",
    "runtime.visualization.evaluation.operations", "runtime.visualization.evaluation.artifacts",
)
REQUIRED_IMPORTS = (
    "toolchain", "scripts.reason_cli", "playground.backend.main",
    "frontend.vision.contracts", "frontend.vision.runtime", *EVALUATION_IMPORTS,
)
EVALUATION_PUBLIC_API = (
    "evaluate_classification", "confusion_matrix", "normalized_confusion_matrix",
    "classification_metrics", "roc_curve", "precision_recall_curve", "rule_coverage",
    "rule_accuracy", "decision_path_frequency", "error_distribution",
    "confidence_distribution", "score_distribution",
)
EVALUATION_SCHEMAS = (
    "classification_evaluation.schema.json", "classification_metrics.schema.json",
    "confusion_matrix.schema.json", "decision_path_evaluation.schema.json",
    "evaluation_render_plan.schema.json", "evaluation_visualization_ir.schema.json",
    "evaluation_visualization_result.schema.json", "evaluation_visualization_spec.schema.json",
    "precision_recall_curve.schema.json", "prediction_evidence.schema.json",
    "roc_curve.schema.json", "rule_evaluation.schema.json",
)
INTEGRITY_ENTRY_POINTS = (
    "reason", "VERSION", "LICENSE", "scripts/reason_cli.py", "toolchain/__main__.py",
    "playground/backend/main.py", "metadata/release_manifest.json",
    "ReasonRuntime/crates/vision-core/Cargo.toml", "frontend/vision/contracts.py",
    "ReasonRuntime/crates/geometry-core/Cargo.toml",
    "VisualizationRuntime/Cargo.toml",
    "ReasonRuntime/crates/reason-object-core/Cargo.toml",
    "ReasonRuntime/Cargo.toml",
    "ClusterRuntime/Cargo.toml",
    "schemas/vision_observation.schema.json",
)


class DistributionError(RuntimeError):
    def __init__(self, code: str, message: str, component: str = "distribution", path: str = "") -> None:
        super().__init__(message)
        self.code, self.component, self.path = code, component, path

    def diagnostic(self) -> dict[str, str]:
        return {"code": self.code, "severity": "fatal" if self.code in {"IF-DC-001", "IF-DC-015"} else "error",
                "component": self.component, "message": str(self), "path": self.path,
                "hint": "Include and validate the required component in the distribution."}


def validate_source_targets(root: Path) -> None:
    root = root.resolve()
    for name in DISTRIBUTION_TARGETS:
        source = (root / name).resolve()
        if not source.is_dir() or root not in source.parents:
            raise DistributionError("IF-DC-001", "Required distribution target is missing.", name, name)
    for package in ("toolchain", "scripts", "frontend", "runtime", "playground"):
        if not (root / package).is_dir():
            raise DistributionError("IF-DC-002", "Required Python package is missing.", package, package)


def _valid_host_safety(report: dict[str, Any]) -> bool:
    """Accept legacy hosts, but never treat a partial scoped report as legacy."""
    if type(report.get("unsafe_blocks")) is not int or report["unsafe_blocks"] != 0:
        return False
    if not {"unsafe_scope", "gpu_enabled", "gpu_unsafe_sites"}.intersection(report):
        return True
    if report.get("unsafe_scope") != ["runtime-cli", "computation-ir"]:
        return False
    gpu = report.get("gpu_enabled")
    if not isinstance(gpu, bool):
        return False
    expected = []
    if gpu:
        expected = ["tensor-gpu/src/lib.rs", "tensor-gpu/src/simd.rs"]
        if os.name == "posix":
            expected.append("tensor-gpu/src/timing.rs")
    return report.get("gpu_unsafe_sites") == expected


def validate_staged_distribution(root: Path, repository_root: Path | None = None) -> dict[str, Any]:
    root = root.resolve()
    for component, relative in COMPONENTS:
        if not (root / relative).exists():
            raise DistributionError("IF-DC-001", "Required distribution target is missing.", component, relative)
    env = os.environ.copy()
    env["PYTHONPATH"] = str(root)
    code = (
        "import importlib,json,sys; names=" + repr(REQUIRED_IMPORTS) + "; "
        "mods=[importlib.import_module(n) for n in names]; "
        "print(json.dumps({'modules':{n:str(m.__file__) for n,m in zip(names,mods)},'sys_path':sys.path}))"
    )
    proc = subprocess.run([sys.executable, "-P", "-c", "import sys;sys.path.insert(0," + repr(str(root)) + ");" + code],
                          cwd=tempfile.gettempdir(), env=env, text=True, capture_output=True)
    if proc.returncode:
        raise DistributionError("IF-DC-003", f"Installed CLI import closure is incomplete: {proc.stderr.strip()}", "python-packages")
    payload = json.loads(proc.stdout)
    for name, filename in payload["modules"].items():
        resolved = Path(filename).resolve()
        if root != resolved and root not in resolved.parents:
            raise DistributionError("IF-DC-004", f"Module {name} resolved outside the install root.", name, str(resolved))
        if repository_root and (repository_root.resolve() == resolved or repository_root.resolve() in resolved.parents):
            raise DistributionError("IF-DC-014", f"Repository path leaked while importing {name}.", name, str(resolved))
    visualization = import_from_distribution(root, "runtime.visualization")
    missing = [name for name in EVALUATION_PUBLIC_API if not hasattr(visualization, name)]
    if missing:
        raise DistributionError("IF-DC-003", f"ML Evaluation public API is incomplete: {missing}", "ml-evaluation")
    for schema in EVALUATION_SCHEMAS:
        if not (root / "schemas" / schema).is_file():
            raise DistributionError("IF-DC-006", "Required ML Evaluation schema is missing.", "ml-evaluation", f"schemas/{schema}")
    vision_binary = _vision_binary(root)
    if vision_binary is None:
        raise DistributionError("IF-DC-001", "Required ReasonRuntime/crates/vision-core native executable is missing.", "vision-runtime", "bin/reason-vision")
    proc = subprocess.run([str(vision_binary), "verify-native"], cwd=tempfile.gettempdir(), text=True, capture_output=True)
    try:
        native = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise DistributionError("IF-DC-003", "ReasonRuntime/crates/vision-core native smoke output is invalid.", "vision-runtime", str(vision_binary)) from error
    if proc.returncode or native.get("ok") is not True or native.get("unsafe_blocks") != 0 or native.get("profile") != "reasonscript-vision-runtime/0.1":
        raise DistributionError("IF-DC-003", "ReasonRuntime/crates/vision-core native smoke validation failed.", "vision-runtime", str(vision_binary))
    if not (root / "schemas/vision_observation.schema.json").is_file():
        raise DistributionError("IF-DC-006", "Vision observation schema is missing.", "vision-runtime", "schemas/vision_observation.schema.json")
    payload["vision_runtime"] = {"path": str(vision_binary), "profile": native.get("profile"), "unsafe_blocks": 0}
    geometry_binary = _geometry_binary(root)
    if geometry_binary is None:
        raise DistributionError("IF-DC-001", "Required Geometry Runtime executable is missing.", "geometry-runtime", "bin/reason-geometry")
    geometry_fixture = root / "canonical_fixtures/vision_runtime/solar_observation.json"
    proc = subprocess.run([str(geometry_binary), "observe", str(geometry_fixture)], cwd=tempfile.gettempdir(), text=True, capture_output=True)
    try:
        geometry_native = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise DistributionError("IF-DC-003", "Geometry Runtime smoke output is invalid.", "geometry-runtime", str(geometry_binary)) from error
    if proc.returncode or geometry_native.get("ok") is not True or geometry_native.get("observation", {}).get("schema_version") != "reasonscript-visual-observation/1.0":
        raise DistributionError("IF-DC-003", "Geometry Runtime smoke validation failed.", "geometry-runtime", str(geometry_binary))
    payload["geometry_runtime"] = {"path": str(geometry_binary), "profile": "reasonscript-visual-observation/1.0"}
    visualization_binary = _visualization_binary(root)
    if visualization_binary is None:
        raise DistributionError("IF-DC-001", "Required Semantic Visualization Runtime executable is missing.", "semantic-visualization-runtime", "bin/reason-visualization")
    proc = subprocess.run([str(visualization_binary), "verify-native"], cwd=tempfile.gettempdir(), text=True, capture_output=True)
    try:
        visualization_native = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise DistributionError("IF-DC-003", "Semantic Visualization Runtime native smoke output is invalid.", "semantic-visualization-runtime", str(visualization_binary)) from error
    if proc.returncode or visualization_native.get("ok") is not True or visualization_native.get("unsafe_blocks") != 0 or visualization_native.get("profile") != "reasonscript-semantic-visualization-runtime/0.1":
        raise DistributionError("IF-DC-003", "Semantic Visualization Runtime native smoke validation failed.", "semantic-visualization-runtime", str(visualization_binary))
    payload["semantic_visualization_runtime"] = {"path": str(visualization_binary), "profile": visualization_native.get("profile"), "unsafe_blocks": 0}
    reasonunit_binary = _reasonunit_binary(root)
    if reasonunit_binary is None:
        raise DistributionError(
            "IF-DC-001",
            "Required Native ReasonUnit Runtime executable is missing.",
            "reasonunit-runtime",
            "bin/reasonunit-runtime-native",
        )
    proc = subprocess.run(
        [str(reasonunit_binary), "verify-native"],
        cwd=tempfile.gettempdir(),
        text=True,
        capture_output=True,
    )
    try:
        reasonunit_native = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise DistributionError(
            "IF-DC-003",
            "Native ReasonUnit Runtime smoke output is invalid.",
            "reasonunit-runtime",
            str(reasonunit_binary),
        ) from error
    if (
        proc.returncode
        or reasonunit_native.get("ok") is not True
        or reasonunit_native.get("unsafe_blocks") != 0
        or reasonunit_native.get("native_execution_provenance")
        != "reasonscript-reasonunit-native-runtime/1.0"
    ):
        raise DistributionError(
            "IF-DC-003",
            "Native ReasonUnit Runtime smoke validation failed.",
            "reasonunit-runtime",
            str(reasonunit_binary),
        )
    payload["reasonunit_runtime"] = {
        "path": str(reasonunit_binary),
        "profile": reasonunit_native.get("native_execution_provenance"),
        "unsafe_blocks": 0,
    }
    runtime_host = _runtime_host_binary(root)
    if runtime_host is None:
        raise DistributionError(
            "IF-DC-001",
            "Required Rust Runtime Host executable is missing.",
            "runtime-host",
            "bin/reason-runtime-host",
        )
    proc = subprocess.run(
        [str(runtime_host), "verify-native"],
        cwd=tempfile.gettempdir(),
        text=True,
        capture_output=True,
    )
    try:
        host_native = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise DistributionError(
            "IF-DC-003", "Rust Runtime Host smoke output is invalid.",
            "runtime-host", str(runtime_host),
        ) from error
    if (
        proc.returncode
        or not isinstance(host_native, dict)
        or host_native.get("ok") is not True
        or not _valid_host_safety(host_native)
        or host_native.get("profile") != "reasonscript-runtime-host/1.0"
    ):
        raise DistributionError(
            "IF-DC-003", "Rust Runtime Host smoke validation failed.",
            "runtime-host", str(runtime_host),
        )
    payload["runtime_host"] = {
        "path": str(runtime_host),
        "profile": host_native.get("profile"),
        "unsafe_blocks": host_native["unsafe_blocks"],
        **{key: host_native[key] for key in ("unsafe_scope", "gpu_enabled", "gpu_unsafe_sites") if key in host_native},
    }
    cluster_binary = _cluster_binary(root)
    if cluster_binary is None:
        raise DistributionError("IF-DC-001", "Required Rust Cluster Runtime executable is missing.", "cluster-runtime", "bin/reason-cluster")
    proc = subprocess.run([str(cluster_binary), "verify-native"], cwd=tempfile.gettempdir(), text=True, capture_output=True)
    try:
        cluster_native = json.loads(proc.stdout)
    except json.JSONDecodeError as error:
        raise DistributionError("IF-DC-003", "Rust Cluster Runtime native smoke output is invalid.", "cluster-runtime", str(cluster_binary)) from error
    if proc.returncode or cluster_native.get("ok") is not True or cluster_native.get("unsafe_blocks") != 0 or cluster_native.get("profile") != "reasonscript-cluster-runtime/0.2":
        raise DistributionError("IF-DC-003", "Rust Cluster Runtime native smoke validation failed.", "cluster-runtime", str(cluster_binary))
    payload["cluster_runtime"] = {"path": str(cluster_binary), "profile": cluster_native.get("profile"), "unsafe_blocks": 0}
    return payload


def _vision_binary(root: Path) -> Path | None:
    name = "reason-vision.exe" if os.name == "nt" else "reason-vision"
    candidates = (
        root / "bin" / name,
        root / "ReasonRuntime" / "target" / "release" / name,
        root / "ReasonRuntime" / "target" / "debug" / name,
    )
    return next((path for path in candidates if path.is_file()), None)


def _reasonunit_binary(root: Path) -> Path | None:
    name = (
        "reasonunit-runtime-native.exe"
        if os.name == "nt"
        else "reasonunit-runtime-native"
    )
    candidates = (
        root / "bin" / name,
        root / "ReasonRuntime" / "target" / "release" / name,
        root / "ReasonRuntime" / "target" / "debug" / name,
    )
    return next((path for path in candidates if path.is_file()), None)


def _visualization_binary(root: Path) -> Path | None:
    name = "reason-visualization.exe" if os.name == "nt" else "reason-visualization"
    candidates = (root / "bin" / name, root / "VisualizationRuntime" / "target" / "release" / name, root / "VisualizationRuntime" / "target" / "debug" / name)
    return next((path for path in candidates if path.is_file()), None)


def _geometry_binary(root: Path) -> Path | None:
    name = "reason-geometry.exe" if os.name == "nt" else "reason-geometry"
    candidates = (root / "bin" / name, root / "ReasonRuntime" / "target" / "release" / name, root / "ReasonRuntime" / "target" / "debug" / name)
    return next((path for path in candidates if path.is_file()), None)


def _runtime_host_binary(root: Path) -> Path | None:
    name = "reason-runtime-host.exe" if os.name == "nt" else "reason-runtime-host"
    candidates = (
        root / "bin" / name,
        root / "ReasonRuntime" / "target" / "release" / name,
        root / "ReasonRuntime" / "target" / "debug" / name,
    )
    return next((path for path in candidates if path.is_file()), None)


def _cluster_binary(root: Path) -> Path | None:
    name = "reason-cluster.exe" if os.name == "nt" else "reason-cluster"
    candidates = (root / "bin" / name, root / "ClusterRuntime" / "target" / "release" / name, root / "ClusterRuntime" / "target" / "debug" / name)
    return next((path for path in candidates if path.is_file()), None)


def import_from_distribution(root: Path, name: str):
    """Import from a staged tree for in-process source validation."""
    original = list(sys.path)
    previous = {key: value for key, value in sys.modules.items() if key == "runtime" or key.startswith("runtime.")}
    try:
        for key in previous:
            sys.modules.pop(key, None)
        sys.path.insert(0, str(root))
        return importlib.import_module(name)
    finally:
        sys.path[:] = original
        for key in list(sys.modules):
            if key == "runtime" or key.startswith("runtime."):
                sys.modules.pop(key, None)
        sys.modules.update(previous)


def inventory(root: Path) -> list[dict[str, Any]]:
    files: list[dict[str, Any]] = []
    for relative in INTEGRITY_ENTRY_POINTS:
        if not (root / relative).is_file():
            raise DistributionError("IF-DC-006", "Required component integrity record source is missing.", "integrity", relative)
    paths = {path for path in root.rglob("*") if path.is_file() and path.suffix != ".pyc" and "__pycache__" not in path.parts}
    for path in sorted(paths):
        files.append({"path": path.relative_to(root).as_posix(), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(), "size_bytes": path.stat().st_size})
    return files


def normalize_project_identifier(name: str) -> str:
    reserved = {"package", "module", "fn", "return", "model", "if", "else", "match", "import", "export"}
    normalized = unicodedata.normalize("NFKC", name).strip().replace("-", "_")
    value = re.sub(r"[^A-Za-z0-9_]", "_", normalized)
    value = re.sub(r"_+", "_", value).strip("_") or "reason_project"
    if value[0].isdigit() or value in reserved:
        value = f"project_{value}"
    return value
