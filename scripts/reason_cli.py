"""Official ReasonScript compiler/runtime CLI used by scripts/dev.py."""

from __future__ import annotations

import argparse
import json
import os
import sys
import tempfile
import tomllib
from pathlib import Path
from typing import Any

from scripts.reason_artifacts import stable_json, write_cli_artifacts
from toolchain.artifacts import validate_artifact_directory
from frontend.diagnostics import render_diagnostics
from toolchain.manifest import Manifest, ManifestError
from toolchain.cli_args import execution_ms
from toolchain.runtime_limits import file_limits, parse_overrides
from toolchain.workspace_cmd import run as run_workspace_command

REPO_ROOT = Path(__file__).resolve().parents[1]
VALID_EXAMPLES_DIR = REPO_ROOT / "examples" / "v0_5"
INVALID_EXAMPLES_DIR = VALID_EXAMPLES_DIR / "invalid"
IGNORED_DIRS = {".git", "node_modules", "target", "dist", "build", ".venv", "__pycache__", "artifacts"}


class CliFileSystemError(Exception):
    pass


def main(argv: list[str] | None = None) -> int:
    try:
        return _main(argv or [])
    except CliFileSystemError as error:
        print(f"ReasonScript CLI filesystem error: {error}", file=sys.stderr)
        return 3
    except Exception as error:
        print(f"ReasonScript CLI internal error: {error}", file=sys.stderr)
        return 4


def _main(argv: list[str]) -> int:
    parser = _build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as error:
        return int(error.code) if isinstance(error.code, int) else 2
    if not hasattr(args, "handler"):
        parser.print_usage(sys.stderr)
        return 2
    return args.handler(args)


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="python3 scripts/dev.py reason", description="ReasonScript CLI")
    subparsers = parser.add_subparsers(dest="subcommand")

    for name in ("check", "analyze", "run", "artifacts", "export"):
        sub = subparsers.add_parser(name)
        sub.add_argument("file")
        sub.add_argument("--compiler-mode", choices=["normal", "strict", "default"], default="normal")
        if name in {"check", "analyze", "run"}:
            sub.add_argument("--json", action="store_true")
        if name == "check":
            sub.add_argument("--diagnostic-format", choices=["text", "json"], default=None)
        if name in {"analyze", "run", "artifacts", "export"}:
            sub.add_argument("--out")
        if name == "run":
            sub.add_argument("--trace", nargs="?", const="delta", choices=["off", "delta", "full", "sampled"], default=None)
            sub.add_argument("--trace-change-format", choices=["expanded", "shared", "auto", "dictionary"])
            sub.add_argument("--trace-checkpoint-format", choices=["dense", "shared", "incremental", "row-delta"])
            sub.add_argument("--trace-state-hash", choices=["positional", "keyed"])
            sub.add_argument("--trace-checkpoint-interval", type=int)
            sub.add_argument("--trace-max-bytes", type=int)
            sub.add_argument("--checkpoint-output")
            sub.add_argument("--pause-after-steps", type=int)
            sub.add_argument("--resume")
            sub.add_argument("--incremental", action="store_true")
            sub.add_argument("--trace-output")
            sub.add_argument("--trace-scope", choices=["events", "all"])
            sub.add_argument("--trace-max-file-bytes", type=int)
            sub.add_argument("--trace-graph", choices=["memory", "disk"])
            sub.add_argument("--trace-max-graph-bytes", type=int)
            sub.add_argument("--allow-read", action="store_true")
            sub.add_argument("--allow-write", action="store_true")
            sub.add_argument("--result-output")
            sub.add_argument("--limit", action="append", default=[], metavar="NAME=N")
            sub.add_argument("--show-limits", action="store_true")
            sub.add_argument("--resident", action="store_true")
            sub.add_argument("--max-execution-ms", type=execution_ms)
            sub.add_argument("--runtime-only", action="store_true", help="omit IDE views for standalone calculations")
        sub.set_defaults(handler={
            "check": cmd_check,
            "analyze": cmd_analyze,
            "run": cmd_run,
            "artifacts": cmd_artifacts,
            "export": cmd_artifacts,
        }[name])

    validate_artifacts = subparsers.add_parser("validate-artifacts")
    validate_artifacts.add_argument("artifact_dir")
    validate_artifacts.add_argument("--json", action="store_true")
    validate_artifacts.set_defaults(handler=cmd_validate_artifacts)

    manifest = subparsers.add_parser("manifest")
    manifest.add_argument("artifact_dir")
    manifest.add_argument("--json", action="store_true")
    manifest.set_defaults(handler=cmd_manifest)

    for name in ("golden", "test-golden", "golden-summary", "update-golden"):
        sub = subparsers.add_parser(name)
        sub.add_argument("corpus_root", nargs="?", default=str(REPO_ROOT / "golden"))
        if name in {"golden", "test-golden"}:
            sub.add_argument("--out")
        sub.add_argument("--json", action="store_true")
        sub.set_defaults(handler=cmd_golden)

    examples = subparsers.add_parser("examples")
    examples.add_argument("--json", action="store_true")
    examples.add_argument("--out")
    examples.set_defaults(handler=cmd_examples)

    build = subparsers.add_parser("build")
    build.add_argument("project_dir")
    build.add_argument("--json", action="store_true")
    build.set_defaults(handler=cmd_build)

    for name in ("workspace", "summary", "index", "scan"):
        sub = subparsers.add_parser(name)
        sub.add_argument("project_dir", nargs="?")
        sub.add_argument("--json", action="store_true")
        if name in {"workspace", "index"}:
            sub.add_argument("--out")
        sub.set_defaults(handler=cmd_workspace_foundation)

    agent_protocol = subparsers.add_parser("agent-protocol")
    agent_protocol.add_argument("project_dir", nargs="?")
    agent_protocol.add_argument("--json", action="store_true")
    agent_protocol.set_defaults(handler=cmd_agent_protocol)

    agent_report_parser = subparsers.add_parser("agent-report")
    agent_report_parser.add_argument("--task", default="Phase 7.5")
    agent_report_parser.add_argument("--status", default="VALIDATED")
    agent_report_parser.add_argument("--tests-passed", type=int, default=0)
    agent_report_parser.add_argument("--artifacts-generated", action="store_true")
    agent_report_parser.add_argument("--out")
    agent_report_parser.add_argument("--json", action="store_true")
    agent_report_parser.set_defaults(handler=cmd_agent_report)

    test = subparsers.add_parser("test")
    test.add_argument("--json", action="store_true")
    test.set_defaults(handler=cmd_examples)
    return parser


def cmd_check(args: argparse.Namespace) -> int:
    result = _check_result(Path(args.file), args.compiler_mode)
    diag_format = getattr(args, "diagnostic_format", None)
    if diag_format == "json":
        from frontend.diagnostics import diagnostics_document
        doc = diagnostics_document(result["diagnostics"])
        print(stable_json(doc), end="")
    elif args.json:
        print(stable_json(result), end="")
    else:
        _print_check(result)
    return 0 if result["ok"] else 1


def cmd_analyze(args: argparse.Namespace) -> int:
    result = _analyze_result(Path(args.file), args.compiler_mode)
    if args.out:
        _write_out(Path(args.out), result)
    if args.json:
        print(stable_json(result), end="")
    else:
        _print_analyze(result)
    return 0 if result["ok"] else 1


def cmd_run(args: argparse.Namespace) -> int:
    try:
        overrides = parse_overrides(getattr(args, "limit", []), getattr(args, "max_execution_ms", None))
    except ValueError as error:
        print(error, file=sys.stderr)
        return 2
    report_limits = getattr(args, "show_limits", False)
    if getattr(args, "resident", False):
        from toolchain.resident import serve
        return serve(args, limit_overrides=overrides)
    # Tracing is opt-in: recording dominates run time on loop-heavy programs.
    # Bare --trace selects delta.
    checkpoint = {}
    if getattr(args, "checkpoint_output", None):
        checkpoint.update(output=args.checkpoint_output, after_steps=args.pause_after_steps)
    if getattr(args, "resume", None):
        checkpoint["resume"] = args.resume
    if getattr(args, "incremental", False):
        checkpoint["incremental"] = True
    for key in ("output", "resume"):
        if key in checkpoint:
            target = (Path(args.file).resolve().parent / checkpoint[key]).resolve()
            if any(name and Path(name).resolve() == target for name in (args.out, args.result_output)):
                raise CliFileSystemError("checkpoint and result paths must be distinct")
    output = getattr(args, "trace_output", None)
    trace_config = {"mode": args.trace or ("delta" if output else "off")}
    if output:
        target = (Path(args.file).resolve().parent / output).resolve()
        if any(name and Path(name).resolve() in (target, Path(str(target) + ".partial"))
               for name in (args.out, args.result_output)):
            raise CliFileSystemError("trace and result output paths must be distinct")
        trace_config["output"] = output
    for name in ("state_hash", "checkpoint_format", "change_format"):
        if value := getattr(args, f"trace_{name}", None):
            if trace_config["mode"] not in ("delta", "sampled"):
                raise CliFileSystemError(f"--trace-{name.replace('_', '-')} requires delta or sampled tracing")
            trace_config[name] = value
    if getattr(args, "trace_scope", None):
        trace_config["scope"] = args.trace_scope
    if getattr(args, "trace_graph", None):
        trace_config["graph"] = args.trace_graph
    for name in ("checkpoint_interval", "max_bytes", "max_file_bytes", "max_graph_bytes"):
        value = getattr(args, f"trace_{name}", None)
        if value is not None:
            if value < 0:
                raise CliFileSystemError(f"--trace-{name.replace('_', '-')} must be nonnegative")
            trace_config[name] = value
    result = _run_result(
        Path(args.file), args.compiler_mode, include_trace=trace_config["mode"] != "off",
        allow_read=args.allow_read, allow_write=args.allow_write, trace_config=trace_config,
        checkpoint=checkpoint or None, runtime_only=getattr(args, "runtime_only", False),
        limit_overrides=overrides, report_limits=report_limits,
    )
    paused = result.get("runtime_result", {}).get("status") == "paused"
    if checkpoint and result.get("ok") and not result.get("runtime_result"):
        raise CliFileSystemError("checkpoints require a native calculation")
    if output and not paused and result.get("ok") and "trace_file" not in result.get("runtime_result", {}):
        raise CliFileSystemError("--trace-output requires a native calculation")
    if args.result_output and not paused and result.get("ok"):
        runtime_result = result.get("runtime_result")
        if not isinstance(runtime_result, dict) or "result" not in runtime_result:
            raise CliFileSystemError(
                "--result-output requires an integrated numerical result"
            )
        # The accepted Integrated Runtime Completeness v0.2 contract exposes
        # only the calculation value through --result-output.  The complete
        # runtime envelope remains available on stdout with --json or through
        # --out.
        _write_result_file(Path(args.result_output), runtime_result["result"])
    if args.out:
        _write_out(Path(args.out), result)
    if args.json or report_limits:
        print(stable_json(result), end="")
    else:
        for event in result.get("console_output", []):
            stream = sys.stderr if event.get("stream") == "stderr" else sys.stdout
            print(event.get("message", ""), file=stream)
        if paused:
            print("Paused at", result["runtime_result"]["checkpoint"]["path"])
        else:
            _print_run(result)
    return 0 if result["ok"] else 1


def cmd_artifacts(args: argparse.Namespace) -> int:
    source = Path(args.file).resolve()
    try:
        out = _artifact_output(source, args.out)
    except (OSError, ValueError) as error:
        print(f"ART-OUT-004: {error}", file=sys.stderr)
        return 2
    result = _analyze_result(source, args.compiler_mode)
    _write_out(out, result)
    print(f"ReasonScript artifacts written\nfile: {result['source_file']}\nout: {out}")
    return 0 if result["ok"] else 1


def _artifact_output(source: Path, explicit: str | None) -> Path:
    project_root = next((parent for parent in (source.parent, *source.parents) if (parent / "reason.toml").is_file()), None)
    if explicit:
        candidate = Path(explicit)
        return (Path.cwd() / candidate).resolve() if not candidate.is_absolute() else candidate.resolve()
    if project_root is None:
        return (Path.cwd() / "artifacts").resolve()
    try:
        manifest = Manifest.load(project_root)
    except ManifestError as exc:
        raise ValueError(str(exc)) from exc
    output = (project_root / manifest.artifacts_directory).resolve()
    if output == source.resolve():
        raise ValueError("artifact output conflicts with source file")
    return output


def cmd_validate_artifacts(args: argparse.Namespace) -> int:
    document = validate_artifact_directory(_resolve_input_path(Path(args.artifact_dir)))
    ok = len(document["diagnostics"]) == 0
    if args.json:
        print(stable_json(document), end="")
    else:
        print("ReasonScript artifact validation " + ("passed" if ok else "failed"))
        if not ok:
            print(render_diagnostics(document["diagnostics"]))
    return 0 if ok else 1


def cmd_manifest(args: argparse.Namespace) -> int:
    path = _resolve_input_path(Path(args.artifact_dir)) / "artifact_manifest.json"
    if not path.is_file():
        raise CliFileSystemError(f"artifact manifest not found: {path}")
    manifest = json.loads(path.read_text(encoding="utf-8"))
    if args.json:
        print(stable_json(manifest), end="")
    else:
        print("ReasonScript artifact manifest")
        print(f"generator: {manifest.get('generator')}")
        print(f"language_version: {manifest.get('language_version')}")
        print(f"artifacts: {len(manifest.get('artifacts', []))}")
    return 0


def cmd_golden(args: argparse.Namespace) -> int:
    from toolchain.golden import run_corpus, update_corpus, validate_corpus, stable_json as golden_stable_json

    root = _resolve_input_path(Path(args.corpus_root))
    if args.subcommand == "update-golden":
        manifest = update_corpus(root)
        if args.json:
            print(golden_stable_json(manifest), end="")
        else:
            print("ReasonScript golden corpus updated")
            print(f"cases: {manifest['total_cases']}")
        return 0
    if args.subcommand == "golden-summary":
        validation = validate_corpus(root)
        result = run_corpus(root) if not validation["diagnostics"] else {"summary": {"total": 0, "passed": 0, "failed": len(validation["diagnostics"]), "skipped": 0}}
        if args.json:
            print(golden_stable_json(result["summary"]), end="")
        else:
            _print_golden_summary(result["summary"])
        return 0 if result["summary"]["failed"] == 0 else 1
    result = run_corpus(root, out_dir=args.out)
    if args.json:
        print(golden_stable_json(result["report"]), end="")
    else:
        _print_golden_summary(result["summary"])
        if result["summary"]["failed"]:
            print(render_diagnostics(result["diagnostics"]["diagnostics"]))
    return 0 if result["summary"]["failed"] == 0 else 1


def _print_golden_summary(summary: dict[str, Any]) -> None:
    print("ReasonScript golden corpus")
    print(f"total: {summary['total']}")
    print(f"passed: {summary['passed']}")
    print(f"failed: {summary['failed']}")
    print(f"skipped: {summary['skipped']}")


def cmd_examples(args: argparse.Namespace) -> int:
    result = _examples_result()
    if args.out:
        out = _resolve_output_dir(Path(args.out))
        out.mkdir(parents=True, exist_ok=True)
        (out / "examples_summary.json").write_text(stable_json(result), encoding="utf-8")
    if args.json:
        print(stable_json(result), end="")
    else:
        print("ReasonScript examples validation")
        print(f"valid_passed: {result['valid_passed']}/{result['valid_total']}")
        print(f"invalid_passed: {result['invalid_passed']}/{result['invalid_total']}")
        print(f"failed: {result['failed']}")
    return 0 if result["ok"] else 1


def cmd_build(args: argparse.Namespace) -> int:
    root = _resolve_input_path(Path(args.project_dir))
    if not root.is_dir():
        raise CliFileSystemError(f"project directory not found: {args.project_dir}")
    files = [
        path for path in sorted(root.rglob("*.rsn"))
        if not any(part in IGNORED_DIRS for part in path.relative_to(root).parts)
    ]
    results = [_check_result(path, "normal") for path in files]
    ok = all(item["ok"] for item in results)
    result = {
        "schema_version": "reasonscript-cli-build/0.1",
        "ok": ok,
        "project_dir": _display_path(root),
        "file_count": len(files),
        "diagnostics": [diag for item in results for diag in item["diagnostics"]],
        "results": results,
    }
    if args.json:
        print(stable_json(result), end="")
    else:
        print("ReasonScript build " + ("passed" if ok else "failed"))
        print(f"project: {_display_path(root)}")
        print(f"files: {len(files)}")
        print(f"diagnostics: {len(result['diagnostics'])}")
    return 0 if ok else 1


def cmd_workspace_foundation(args: argparse.Namespace) -> int:
    argv = []
    if getattr(args, "project_dir", None):
        argv.append(args.project_dir)
    if getattr(args, "json", False):
        argv.append("--json")
    if getattr(args, "out", None):
        argv.extend(["--out", args.out])
    return run_workspace_command(args.subcommand, argv, Path.cwd())


def cmd_agent_protocol(args: argparse.Namespace) -> int:
    from toolchain.agent_protocol_cmd import emit_protocol

    root = _resolve_input_path(Path(args.project_dir)) if args.project_dir else REPO_ROOT
    return emit_protocol(root, args.json)


def cmd_agent_report(args: argparse.Namespace) -> int:
    from toolchain.agent_protocol import agent_report
    from toolchain.agent_protocol_cmd import emit_report

    report = agent_report(
        task=args.task,
        status=args.status,
        tests_passed=args.tests_passed,
        artifacts_generated=args.artifacts_generated,
    )
    out_dir = _resolve_output_dir(Path(args.out)) if args.out else None
    return emit_report(report, out_dir, args.json)


def _check_result(path: Path, compiler_mode: str) -> dict[str, Any]:
    from toolchain.graph_source import is_graph_operation_source

    source = _read_source(path)
    if path.suffix == ".rsn" and is_graph_operation_source(source):
        from toolchain.reason_object_graph.language import compile_graph_source

        try:
            compile_graph_source(source)
        except ValueError as error:
            code, _, message = str(error).partition(": ")
            response = {"ok": False, "diagnostics": [
                {"code": code, "message": message, "stage": "surface_ast"}
            ]}
        else:
            response = {"ok": True, "diagnostics": []}
    else:
        response = _analyze_endpoint_response(path, compiler_mode, source=source)
    return {
        "schema_version": "reasonscript-cli-check/0.1",
        "ok": response["ok"],
        "source_file": _display_path(path),
        "compiler_mode": compiler_mode,
        "diagnostics": _cli_diagnostics(response.get("diagnostics", []), path),
    }


def _analyze_result(path: Path, compiler_mode: str) -> dict[str, Any]:
    response = _analyze_endpoint_response(path, compiler_mode)
    diagnostics = _cli_diagnostics(response.get("diagnostics", []), path)
    artifacts = response.get("artifacts") if isinstance(response.get("artifacts"), dict) else {}
    cli_artifacts = {
        "surface_ast": artifacts.get("ast"),
        "semantic_ast": artifacts.get("semantic_ast"),
        "reason_ir": artifacts.get("reason_ir"),
        "execution_plan": artifacts.get("execution_plan"),
        "simulation": artifacts.get("simulation"),
        "knowledge": artifacts.get("knowledge"),
        "validation": artifacts.get("validation"),
    }
    return {
        "ok": response["ok"],
        "schema_version": "reasonscript-cli-analyze/0.1",
        "source_file": _display_path(path),
        "compiler_mode": compiler_mode,
        "diagnostics": diagnostics,
        "project_state": response,
        "artifacts": cli_artifacts,
    }


def _run_result(path: Path, compiler_mode: str, *, include_trace: bool, allow_read: bool = False, allow_write: bool = False, trace_config: dict[str, Any] | None = None, checkpoint: dict | None = None, runtime_only: bool = False, limit_overrides: dict | None = None, report_limits: bool = False) -> dict[str, Any]:
    ir = None
    if runtime_only:
        from toolchain.calculation_cache import compile_calculation
        try:
            ir, cache = compile_calculation(_read_source(path), compiler_mode)
        except (ValueError, SyntaxError):
            # Use full diagnostics for invalid and symbolic programs.
            pass
    if ir is not None:
        result = {
            "ok": True, "source_file": _display_path(path), "compiler_mode": compiler_mode,
            "diagnostics": [], "artifacts": {}, "execution_mode": "integrated-rust",
            "ir_cache": cache,
        }
    else:
        analyze = _analyze_result(path, compiler_mode)
        simulation = analyze["artifacts"].get("simulation") if isinstance(analyze.get("artifacts"), dict) else {}
        knowledge = analyze["artifacts"].get("knowledge") if isinstance(analyze.get("artifacts"), dict) else {}
        views = analyze["project_state"].get("views", {}) if isinstance(analyze.get("project_state"), dict) else {}
        output = views.get("output", {}) if isinstance(views, dict) else {}
        result = {
            "schema_version": "reasonscript-cli-run/0.1",
            "ok": analyze["ok"],
            "source_file": analyze["source_file"],
            "compiler_mode": compiler_mode,
            "diagnostics": analyze["diagnostics"],
            "goal_reached": simulation.get("goal_reached") if isinstance(simulation, dict) else None,
            "runtime_output": output.get("events", []) if isinstance(output, dict) else [],
            "knowledge": knowledge,
            "project_state": analyze["project_state"],
            "artifacts": analyze["artifacts"],
            "execution_mode": "symbolic",
        }
        if include_trace:
            result["trace"] = simulation.get("trace", []) if isinstance(simulation, dict) else []
        if not analyze["ok"]:
            return result
        from frontend.language_surface.nodes import CalculationNode
        from frontend.language_surface.parser import parse
        program = parse(_read_source(path))
    if ir is not None or any(isinstance(item, CalculationNode) for module in program.modules for item in module.body):
        from toolchain.runtime_dispatch import RustDispatchError, execute_rust_program, execute_rust_ir

        resource_root = _resolve_input_path(path).resolve().parent
        result["artifacts"]["runtime_dispatch"] = {
            "attempted": "rust_computation_vm",
            "selected": "rust_computation_vm",
        }
        try:
            try:
                limits = file_limits(_resolve_input_path(path), limit_overrides)
            except (OSError, ValueError) as error:
                raise RustDispatchError("invalid_runtime_limit", "RTH-PROTO-004", str(error)) from error
            execute = execute_rust_ir if ir is not None else execute_rust_program
            runtime_result = execute(
                ir if ir is not None else program,
                resource_root,
                allow_read,
                allow_write,
                include_trace=include_trace,
                **limits,
                **({"report_limits": True} if report_limits else {}),
                **({"checkpoint": checkpoint} if checkpoint else {}),
                **({"trace_config": trace_config} if trace_config is not None else {}),
            )
            result["runtime_result"] = runtime_result
            result["console_output"] = runtime_result.get("console_output", [])
            result["execution_mode"] = "integrated-rust"
            if runtime_result.get("status") == "paused":
                result.update(goal_reached=False, runtime_output=[], status="paused")
                return result
            result["runtime_output"] = [runtime_result["result"]]
            result["goal_reached"] = True
            if not runtime_only:
                result["artifacts"]["runtime_result"] = runtime_result
                result["artifacts"]["tensor_metadata"] = runtime_result["tensor_metadata"]
            if include_trace:
                result["trace"] = runtime_result["tensor_trace"] + runtime_result["loop_trace"] + runtime_result["vision_trace"] + runtime_result.get("reasoning_trace", [])
        except RustDispatchError as error:
            diagnostic = error.to_diagnostic()
            diagnostic["source_file"] = _display_path(path)
            result["ok"] = False
            result["goal_reached"] = False
            result["execution_mode"] = "integrated-rust"
            result["artifacts"]["runtime_dispatch"]["failure_reason"] = error.reason
            result["diagnostics"].append(diagnostic)
    return result


def _write_result_file(path: Path, value: Any) -> None:
    target = path if path.is_absolute() else Path.cwd() / path
    target = target.resolve()
    target.parent.mkdir(parents=True, exist_ok=True)
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ) + "\n"
    temporary: str | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            prefix=f".{target.name}.",
            dir=target.parent,
            delete=False,
        ) as handle:
            temporary = handle.name
            handle.write(encoded)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, target)
        temporary = None
    except (OSError, ValueError) as error:
        raise CliFileSystemError(
            f"cannot write runtime result {target}: {error}"
        ) from error
    finally:
        if temporary and Path(temporary).exists():
            Path(temporary).unlink()


def _analyze_endpoint_response(path: Path, compiler_mode: str, *, source: str | None = None) -> dict[str, Any]:
    from playground.backend.main import SourceRequest, analyze_endpoint

    if source is None:
        source = _read_source(path)
    req = SourceRequest(source=source, filename=_display_path(path), compiler_mode=compiler_mode)
    return analyze_endpoint(req)


def _read_source(path: Path) -> str:
    resolved = _resolve_input_path(path)
    if not resolved.exists():
        raise CliFileSystemError(f"file not found: {path}")
    if not resolved.is_file():
        raise CliFileSystemError(f"not a file: {path}")
    try:
        return resolved.read_text(encoding="utf-8")
    except OSError as error:
        raise CliFileSystemError(f"cannot read {path}: {error}") from error


def _resolve_input_path(path: Path) -> Path:
    return path if path.is_absolute() else Path.cwd() / path


def _resolve_output_dir(path: Path) -> Path:
    return path if path.is_absolute() else Path.cwd() / path


def _display_path(path: Path) -> str:
    resolved = _resolve_input_path(path).resolve()
    try:
        return str(resolved.relative_to(REPO_ROOT))
    except ValueError:
        return str(resolved)


def _cli_diagnostics(diagnostics: list[dict[str, Any]], path: Path) -> list[dict[str, Any]]:
    result = []
    if _resolve_input_path(path).suffix != ".rsn":
        result.append({
            "severity": "warning",
            "code": "CLI-001",
            "message": "ReasonScript source files should use the .rsn extension.",
            "stage": "source",
            "source_file": _display_path(path),
            "line": None,
            "column": None,
            "evidence": None,
        })
    for item in diagnostics:
        code = item.get("code")
        if code == "LL-001C-MODULE-COMPAT-INFO":
            continue
        message = item.get("message", "Unknown diagnostic")
        if code and isinstance(message, str) and message.startswith(f"{code} "):
            message = message[len(str(code)) + 1:]
        diag_dict: dict[str, Any] = {
            "severity": item.get("severity", "error"),
            "code": code,
            "message": message,
            "stage": item.get("stage") or item.get("phase"),
            "source_file": _display_path(path),
            "line": item.get("line"),
            "column": item.get("column"),
            "evidence": item.get("evidence"),
        }
        for key in ("title", "help", "span", "location", "fix", "fix_candidates", "related_locations", "uri"):
            if key in item:
                diag_dict[key] = item[key]
        result.append(diag_dict)
    return result


def _write_out(path: Path, result: dict[str, Any]) -> None:
    try:
        write_cli_artifacts(_resolve_output_dir(path), result)
    except OSError as error:
        raise CliFileSystemError(f"cannot write output directory {path}: {error}") from error


def _print_check(result: dict[str, Any]) -> None:
    print("ReasonScript check " + ("passed" if result["ok"] else "failed"))
    print(f"file: {result['source_file']}")
    if result["ok"]:
        print(f"diagnostics: {len(result['diagnostics'])}")
    else:
        _print_diagnostics(result["diagnostics"])


def _print_analyze(result: dict[str, Any]) -> None:
    print("ReasonScript analyze " + ("passed" if result["ok"] else "failed"))
    print(f"file: {result['source_file']}")
    stages = result.get("project_state", {}).get("pipeline", {}).get("stages", [])
    if stages:
        print("pipeline:")
        for stage in stages:
            print(f"  {stage['id']}: {stage['status']}")
    print("artifacts: available" if result.get("artifacts") else "artifacts: unavailable")
    print(f"diagnostics: {len(result['diagnostics'])}")
    if not result["ok"]:
        _print_diagnostics(result["diagnostics"])


def _print_run(result: dict[str, Any]) -> None:
    print("ReasonScript run " + ("passed" if result["ok"] else "failed"))
    print(f"file: {result['source_file']}")
    if result["ok"]:
        trace = result.get("trace")
        if trace is None:
            simulation = result.get("artifacts", {}).get("simulation", {})
            trace = simulation.get("trace", []) if isinstance(simulation, dict) else []
        knowledge = result.get("knowledge", {})
        print(f"goal_reached: {str(result.get('goal_reached')).lower()}")
        print(f"trace_steps: {len(trace)}")
        print(f"knowledge_items: {knowledge.get('knowledge_count', 0) if isinstance(knowledge, dict) else 0}")
    else:
        first = next((d for d in result["diagnostics"] if d.get("severity") == "error"), None)
        if first:
            print(f"stage: {first.get('stage')}")
        _print_diagnostics(result["diagnostics"])


def _print_diagnostics(diagnostics: list[dict[str, Any]]) -> None:
    rendered = render_diagnostics(diagnostics)
    if rendered:
        print(rendered)


def _examples_result() -> dict[str, Any]:
    valid_files = sorted(path for path in VALID_EXAMPLES_DIR.glob("*.rsn") if path.is_file())
    invalid_files = sorted(path for path in INVALID_EXAMPLES_DIR.glob("*.rsn") if path.is_file())
    valid = [_example_check(path, expect_ok=True) for path in valid_files]
    invalid = [_example_check(path, expect_ok=False) for path in invalid_files]
    failed = [item for item in valid + invalid if not item["passed"]]
    return {
        "schema_version": "reasonscript-cli-examples/0.1",
        "ok": not failed,
        "valid_total": len(valid),
        "valid_passed": sum(1 for item in valid if item["passed"]),
        "invalid_total": len(invalid),
        "invalid_passed": sum(1 for item in invalid if item["passed"]),
        "failed": len(failed),
        "results": valid + invalid,
    }


def _example_check(path: Path, *, expect_ok: bool) -> dict[str, Any]:
    result = _check_result(path, "normal")
    codes = [item.get("code") for item in result["diagnostics"]]
    return {
        "file": _display_path(path),
        "expected_ok": expect_ok,
        "actual_ok": result["ok"],
        "passed": result["ok"] is expect_ok,
        "diagnostic_codes": codes,
    }
