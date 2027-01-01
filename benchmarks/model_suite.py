"""CPU model workloads. Run from the checkout with python3 -m benchmarks.model_suite."""
import json
import multiprocessing
import os
import subprocess
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from frontend.computation_ir import lower_program
from frontend.computation_ir.optimizer import optimize_program
from frontend.computation_ir.rust_bridge import run_ir
from frontend.language_surface import parse, validate

HERE = Path(__file__).resolve().parent
TRAINABLE = ("linear", "multi", "mlp", "conv")
SOURCES = {name: HERE / "models" / f"{name}.rsn" for name in TRAINABLE}
SOURCES["graph"] = HERE.parent / "examples/inference_scale/main.rsn"
SOURCES["semantic"] = SOURCES["mlp"]


def compile_model(name):
    ast = parse(SOURCES[name].read_text(encoding="utf-8"))
    validate(ast)
    return optimize_program(lower_program(ast))


def execute(ir, directory, entry, inputs):
    start = perf_counter_ns()
    run = run_ir(ir, cwd=directory, entry=entry, inputs=inputs, benchmark_metrics=True)
    elapsed = perf_counter_ns() - start
    if not run.ok:
        raise RuntimeError(f"{entry}: {run.error_code} {run.error_message}")
    value, = run.calculation_results.values()
    metrics = run.metadata["runtime_metrics"]
    return value, dict(elapsed_ns=elapsed, vm_ns=metrics["runtime_execution_ns"])


def graph_input():
    units, trusted = [], []
    for name, start, end in [("ab", 0, 1), ("bc", 1, 2)]:
        edge = dict(unit_id=name, subject=start, object=end, predicate=1, polarity=1, revision=1)
        evidence = "source-" + name
        trusted.append(dict(edge, evidence_id=evidence))
        units.append(dict(edge, unit_kind="RU", semantic_status="VERIFIED",
                          state_representation="discrete", evidence=[evidence],
                          dependencies=[], proof_path=[], provenance=["observations"],
                          validation_status="VALID", current_revision=1,
                          negative_evidence=[], revoked=False))
    return dict(units=units, trusted=trusted, entities=[0, 1, 2],
                start=0, goal=2, depth=2, work_budget=1000)


def observation(positive=True):
    return dict(id="record", subject="sample", revision=1, positive=positive)


def weights(directory):
    return {p.name: p.read_bytes() for p in directory.glob("*.rstensor")
            if p.name != "prediction.rstensor"}


def measure(profiler, name, directory, entry, inputs):
    # Sample RSS before starting the instrumented replay.
    ir = compile_model(name)
    initial_weights = weights(directory)
    value, stats = execute(ir, directory, entry, inputs)
    if sys.platform in ("darwin", "linux"):
        import resource
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        stats["peak_rss_bytes"] = rss * (1024 if sys.platform == "linux" else 1)
    else:
        stats["peak_rss_bytes"] = None
    stats.update(result=value, source_bytes=SOURCES[name].stat().st_size,
                 weight_bytes=sum(map(len, weights(directory).values())))
    # Replay separately so allocator counters cannot distort host timings.
    with TemporaryDirectory() as scratch:
        for filename, data in initial_weights.items():
            (Path(scratch) / filename).write_bytes(data)
        request = Path(scratch) / "request.json"
        request.write_text(json.dumps(dict(program=ir, entry=entry, inputs=inputs)))
        result = subprocess.run([profiler, request, "model"], cwd=scratch,
                                check=True, capture_output=True, text=True, timeout=30)
        stats.update(json.loads(result.stdout))
    return stats


def main():
    build = subprocess.run(
        ["cargo", "build", "--release", "--locked", "-p", "reasonscript-computation-runtime-cli",
         "--bin", "reason-runtime-host", "--example", "reasoning_state_profile",
         "--message-format=json-render-diagnostics"],
        cwd=HERE.parent / "ReasonRuntime", stdout=subprocess.PIPE, text=True, check=True)
    binaries = {item["target"]["name"]: item["executable"]
                for item in map(json.loads, build.stdout.splitlines()) if item.get("executable")}
    profiler = binaries["reasoning_state_profile"]
    os.environ.update(REASONSCRIPT_RUNTIME_HOST=binaries["reason-runtime-host"],
                      REASONSCRIPT_GPU="0", REASONSCRIPT_NUMERIC_MODE="compat-reference",
                      REASONSCRIPT_TENSOR_SAVE_F16="0")
    report = {}
    with TemporaryDirectory() as tmp, multiprocessing.get_context("spawn").Pool(
        1, maxtasksperchild=1
    ) as pool:
        def record(label, name, entry, **inputs):
            directory = Path(tmp) / name
            directory.mkdir(exist_ok=True)
            report[label] = pool.apply(measure, (profiler, name, directory, entry, inputs))

        for name in TRAINABLE:
            record(name + "_train", name, "Fit", steps=32, resume=False)
            record(name + "_reload", name, "Fit", steps=0, resume=True)
        record("graph", "graph", "Summarize", **graph_input())
        facts = dict(subject="sample", revision=1, facts=[observation()])
        record("hybrid", "mlp", "Assess", a=9.0, b=0.2, **facts)
        record("semantic", "semantic", "Decide", **facts)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
