"""Thin `reason cluster` adapter for the Rust Cluster Runtime binary.

The existing Python toolchain only compiles `.rsn` into the established
artifact bundle. Planning, execution, validation, comparison, workers, and
artifact generation are implemented by `ClusterRuntime` in Rust.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path
from typing import Any

from toolchain.runtime_platform import native_executable


def run(command: str, args: list[str], project_root: Path) -> int:
    if command != "cluster" or not args:
        _usage()
        return 1
    subcommand = args[0]
    if subcommand in {"visual", "runtime"}:
        return _run_visual(args[1:], project_root, [subcommand])
    if subcommand == "dynamic":
        return _run_dynamic(args[1:], project_root)
    if subcommand == "validate":
        target = _positional(args[1:])
        if target is None:
            _usage()
            return 1
        return _invoke(project_root, ["validate", str(_path(project_root, target))])
    if subcommand == "test-model":
        rust_args = ["test-model"]
        for option in ("--scenario", "--workers", "--mode"):
            value = _option(args, option)
            if value is not None:
                rust_args.extend([option, value])
        return _invoke(project_root, rust_args)
    source = _positional(args[1:])
    if subcommand not in {"plan", "run", "simulate", "compare"} or source is None:
        _usage()
        return 1
    source_path = _path(project_root, source)
    from scripts.reason_cli import _analyze_result
    bundle = _analyze_result(source_path, "normal")
    computation_ir = _computation_ir(source_path)
    if computation_ir is not None:
        bundle["artifacts"]["computation_ir"] = computation_ir
    config_path = _option(args, "--config")
    config: dict[str, Any] | None = None
    if config_path is not None:
        try:
            config = json.loads(_path(project_root, config_path).read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            print(f"CRR-CFG-001: {error}")
            return 1
    envelope = {"bundle": bundle, "config": config, "workers": _int_option(args, "--workers", 2),
                "runtime": _runtime_context(project_root, source_path)}
    rust_args = [subcommand]
    artifacts = _option(args, "--artifacts-dir")
    if artifacts is not None:
        rust_args.extend(["--artifacts-dir", str(_path(project_root, artifacts))])
    return _invoke(project_root, rust_args, envelope)


def _invoke(project_root: Path, args: list[str], stdin: dict[str, Any] | None = None) -> int:
    distribution_root = Path(__file__).resolve().parents[1]
    crate = distribution_root / "ClusterRuntime"
    name = native_executable("reason-cluster")
    installed = distribution_root / "bin" / name
    binary = crate / "target" / "debug" / name
    sources = [*(crate / "src").rglob("*.rs"), *(distribution_root / "ReasonRuntime/crates/geometry-core/src").glob("*.rs"), *(distribution_root / "ReasonRuntime/crates/vision-core/src").glob("*.rs")]
    if installed.is_file():
        command = [str(installed), *args]
    elif binary.is_file() and binary.stat().st_mtime_ns >= max(path.stat().st_mtime_ns for path in sources):
        command = [str(binary), *args]
    else:
        command = ["cargo", "run", "--offline", "--quiet", "--manifest-path", str(crate / "Cargo.toml"), "--bin", "reason-cluster", "--", *args]
    result = subprocess.run(
        command,
        cwd=project_root,
        input=json.dumps(stdin, ensure_ascii=False, sort_keys=True) if stdin is not None else None,
        text=True,
        check=False,
    )
    return result.returncode


def _computation_ir(source_path: Path) -> dict[str, Any] | None:
    """Lower once in the coordinator; workers receive only frozen IR JSON."""
    try:
        from frontend.computation_ir import lower_program, validate_program
        from frontend.computation_ir.optimizer import optimize_program
        from frontend.language_surface.parser import parse
        program = optimize_program(lower_program(parse(source_path.read_text(encoding="utf-8"))))
        return program if not validate_program(program) else None
    except (OSError, ValueError, SyntaxError):
        return None


def _runtime_context(project_root: Path, source_path: Path) -> dict[str, Any]:
    name = native_executable("reason-runtime-host")
    home = os.environ.get("REASONSCRIPT_HOME")
    candidates = ([Path(home) / "current" / "bin" / name] if home else []) + [
        Path(__file__).resolve().parents[1] / "bin" / name,
        project_root / "bin" / name,
        project_root / "ReasonRuntime" / "target" / "debug" / name,
        project_root / "ReasonRuntime" / "target" / "release" / name,
    ]
    host = next((path for path in candidates if path.is_file()), None)
    return {
        "host": str(host) if host else None,
        "resource_root": str(source_path.parent.resolve()),
        "filesystem_read": False,
        "filesystem_write": False,
        "backend": "RuntimeReal",
    }


def _run_dynamic(args: list[str], project_root: Path) -> int:
    if not args:
        _usage()
        return 1
    subcommand = args[0]
    if subcommand in {"visual", "runtime"}:
        return _run_visual(args[1:], project_root, ["dynamic", subcommand])
    if subcommand == "validate":
        target = _positional(args[1:])
        return _invoke(project_root, ["dynamic", "validate", str(_path(project_root, target))]) if target else 1
    if subcommand == "test-model":
        rust_args = ["dynamic", "test-model"]
        for option in ("--scenario", "--workers"):
            value = _option(args, option)
            if value is not None:
                rust_args.extend([option, value])
        return _invoke(project_root, rust_args)
    source = _positional(args[1:])
    if subcommand not in {"plan", "run", "simulate", "compare"} or source is None:
        _usage()
        return 1
    from scripts.reason_cli import _analyze_result
    bundle = _analyze_result(_path(project_root, source), "normal")
    def load(option: str) -> dict[str, Any] | None:
        value = _option(args, option)
        return json.loads(_path(project_root, value).read_text(encoding="utf-8")) if value else None
    try:
        envelope = {"bundle": bundle, "cluster_config": load("--cluster-config"), "dynamic_config": load("--dynamic-config"), "workers": _int_option(args, "--workers", 2)}
    except (OSError, json.JSONDecodeError) as error:
        print(f"DRU-PRP-001: {error}")
        return 1
    rust_args = ["dynamic", subcommand]
    artifacts = _option(args, "--artifacts-dir")
    if artifacts:
        rust_args.extend(["--artifacts-dir", str(_path(project_root, artifacts))])
    return _invoke(project_root, rust_args, envelope)


def _run_visual(args: list[str], project_root: Path, native_args: list[str]) -> int:
    source = _positional(args)
    if source is None:
        _usage()
        return 1
    try:
        envelope = json.loads(_path(project_root, source).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        print(f"VGR-CLI-001: {error}")
        return 1
    return _invoke(project_root, native_args, envelope)


def _option(args: list[str], name: str) -> str | None:
    if name not in args:
        return None
    index = args.index(name)
    return args[index + 1] if index + 1 < len(args) else None


def _int_option(args: list[str], name: str, default: int) -> int:
    value = _option(args, name)
    try:
        return int(value) if value is not None else default
    except ValueError:
        return default


def _positional(args: list[str]) -> str | None:
    skip = False
    valued = {"--config", "--cluster-config", "--dynamic-config", "--artifacts-dir", "--workers", "--scenario", "--mode"}
    for arg in args:
        if skip:
            skip = False
            continue
        if arg in valued:
            skip = True
            continue
        if arg.startswith("--"):
            continue
        return arg
    return None


def _path(root: Path, value: str) -> Path:
    path = Path(value)
    return path if path.is_absolute() else root / path


def _usage() -> None:
    print("Usage: reason cluster plan <source.rsn> --config <cluster.json> [--json]")
    print("       reason cluster run <source.rsn> --config <cluster.json> --artifacts-dir <dir> [--json]")
    print("       reason cluster simulate <source.rsn> --workers <count> [--json]")
    print("       reason cluster validate <artifact-dir> [--json]")
    print("       reason cluster compare <source.rsn> --config <cluster.json> [--json]")
    print("       reason cluster test-model --scenario <name> --workers <count> [--json]")
    print("       reason cluster dynamic <plan|run|simulate|compare> <source.rsn> --dynamic-config <dynamic.json> [--json]")
    print("       reason cluster dynamic validate <artifact-dir> [--json]")
    print("       reason cluster dynamic test-model --scenario <name> --workers <count> [--json]")
    print("       reason cluster dynamic runtime <tasks.json> [--json]")
    print("       reason cluster dynamic visual <tasks.json> [--json]")
